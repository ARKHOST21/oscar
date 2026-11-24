//! Filling a saved payment card or address into a checkout form, the way
//! logins are filled (see [`crate::vault`]): the page origin is checked
//! against the item's sites in Rust and again inside every page function
//! that writes; values travel as call arguments, never in script text; the
//! form is never submitted. The card number is registered with the
//! redactor and, with the security code, scrubbed from every later output
//! of the session; screenshots are refused in that session afterwards.
//!
//! Limits: only the top-level document (and open shadow roots) is searched.
//! Card fields inside a payment provider's frame (a different origin) are
//! not filled; the user enters the card there.

use crate::BrowserTool;
use crate::session::Session;
use crate::vault::{
    FILL_BUDGET, FillError, ORIGIN_OK, SETTLE, call_on, checked_origin, cleanup, element, eval_in,
    isolated_world, live, nonce, origin_spec, outcome,
};
use oscar_core::Secret;
use oscar_vault::{AddressFields, Binding, Card};
use serde_json::{Value, json};

/// What a form fill achieved: the fields filled (by name, never a value).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilledForm {
    pub fields: Vec<String>,
    pub origin: String,
}

/// Every input, select and textarea a person could fill.
const FORM_HELPERS: &str = r#"
const els = [];
const walk = (root) => {
  root.querySelectorAll('input, select, textarea').forEach(e => els.push(e));
  root.querySelectorAll('*').forEach(e => { if (e.shadowRoot) walk(e.shadowRoot); });
};
walk(document);
els.forEach(e => e.removeAttribute('data-oscar-vault'));
const shown = (e) => {
  if (e.disabled || e.readOnly) return false;
  const ty = (e.type || '').toLowerCase();
  if (['hidden', 'submit', 'button', 'reset', 'image', 'file', 'checkbox', 'radio'].includes(ty)) return false;
  if (e.checkVisibility && !e.checkVisibility({visibilityProperty: true})) return false;
  const r = e.getBoundingClientRect();
  if (r.width < 1 || r.height < 1) return false;
  const s = getComputedStyle(e);
  return s.visibility !== 'hidden' && s.display !== 'none';
};
const tokens = (e) => (e.getAttribute('autocomplete') || '').toLowerCase().split(/\s+/).filter(Boolean);
const words = (e) => [e.name, e.id, e.getAttribute('aria-label'), e.placeholder, e.getAttribute('title'),
  ...(e.labels ? Array.from(e.labels).map(l => l.innerText) : [])].filter(Boolean).join(' ').toLowerCase();
const visible = els.filter(shown);
const used = new Set();
const pick = (pool, token, pattern, exclude) => {
  let hit = token ? pool.find(e => !used.has(e) && tokens(e).includes(token)) : null;
  if (!hit && pattern) hit = pool.find(e => !used.has(e)
    && !tokens(e).some(t => (t.startsWith('cc-') || t.startsWith('address-') || t === 'street-address') && t !== token)
    && pattern.test(words(e)) && !(exclude && exclude.test(words(e))));
  if (hit) used.add(hit);
  return hit || null;
};
const kind = (e) => e ? (e.tagName === 'SELECT' ? 'select' : (e.tagName === 'TEXTAREA' ? 'textarea' : 'input')) : null;
"#;

fn inspect_card(nonce: &str) -> String {
    format!(
        r#"/*oscar:wallet-card*/(() => {{
const N = {nonce};
{FORM_HELPERS}
const number = pick(visible, 'cc-number', /card.?num|cc.?num|cardnumber|card.?no\b|kartennummer|num[eé]ro.?de.?(la.?)?carte|n[uú]mero.?de.?tarjeta/);
const name = pick(visible, 'cc-name', /name.?on.?card|card.?holder|cardholder|cc.?name|karteninhaber|titulaire/);
const exp = pick(visible, 'cc-exp', /expir|exp.?date|valid.?(thru|until)|mm.?\/.?yy|ablauf/, /month|year|monat|jahr/);
let month = null, year = null;
if (!exp) {{
  month = pick(visible, 'cc-exp-month', /exp.*(month|mm)|month|monat|mois|\bmes\b/);
  year = pick(visible, 'cc-exp-year', /exp.*(year|yy)|year|jahr|ann[eé]e|a[nñ]o/);
}}
const csc = pick(visible, 'cc-csc', /cvc|cvv|csc|security.?code|card.?code|verification|pr[uü]fziffer/);
const stamp = (e, tag) => {{ if (e) e.setAttribute('data-oscar-vault', N + ':' + tag); }};
stamp(number, 'number'); stamp(name, 'name'); stamp(exp, 'exp'); stamp(month, 'month'); stamp(year, 'year'); stamp(csc, 'csc');
return {{number: kind(number), name: kind(name), exp: kind(exp), month: kind(month), year: kind(year), csc: kind(csc),
  exp_max: exp ? exp.maxLength : -1, exp_hint: exp ? ((exp.placeholder || '') + ' ' + words(exp)).toLowerCase() : '',
  year_max: year && year.tagName !== 'SELECT' ? year.maxLength : -1}};
}})()"#,
        nonce = json!(nonce)
    )
}

fn inspect_address(nonce: &str) -> String {
    format!(
        r#"/*oscar:wallet-address*/(() => {{
const N = {nonce};
{FORM_HELPERS}
const pool = visible.filter(e => (e.type || '').toLowerCase() !== 'password' && !tokens(e).some(t => t.startsWith('cc-')));
const f = {{}};
f.given = pick(pool, 'given-name', /first.?name|given.?name|vorname|pr[eé]nom/);
f.family = pick(pool, 'family-name', /last.?name|family.?name|surname|nachname|apellido/);
if (!f.given && !f.family) f.name = pick(pool, 'name', /full.?name|\bname\b|recipient|empf[aä]nger/, /user|login|company|card|first|last|email/);
f.organization = pick(pool, 'organization', /company|organi[sz]ation|firma|business/);
f.street1 = pick(pool, 'address-line1', null) || pick(pool, 'street-address', null)
  || pick(pool, null, /address.?(line)?.?1|street|addr(ess)?1?\b|stra(ss|ß)e|adresse/, /line.?2|e-?mail|apt|suite/);
f.street2 = pick(pool, 'address-line2', /address.?(line)?.?2|apt|apartment|suite|unit|addr(ess)?2|adresszusatz/);
f.city = pick(pool, 'address-level2', /city|town|locality|\bort\b|stadt|ville|ciudad/);
f.region = pick(pool, 'address-level1', /state|province|region|county|bundesland/);
f.postal_code = pick(pool, 'postal-code', /zip|postal|post.?code|plz|code.?postal/);
f.country = pick(pool, 'country', null) || pick(pool, 'country-name', /country|\bland\b|pays|pa[ií]s/);
f.phone = pick(pool, 'tel', /phone|mobile|telefon|\btel\b/);
f.email = pick(pool, 'email', /e-?mail/);
const kinds = {{}};
for (const [k, e] of Object.entries(f)) {{
  if (e) {{ e.setAttribute('data-oscar-vault', N + ':addr:' + k); kinds[k] = kind(e); }}
}}
return kinds;
}})()"#,
        nonce = json!(nonce)
    )
}

/// The native value setter, then `input`/`change`; kept when the page's
/// formatting left the same characters (spaces, dashes and case aside).
fn soft_write_fn() -> String {
    format!(
        r#"function (value, S) {{
  {ORIGIN_OK}
  if (!okOrigin) return {{ok: false, why: 'origin'}};
  if (!this.isConnected || this.ownerDocument !== document) return {{ok: false, why: 'detached'}};
  if (this.disabled || this.readOnly) return {{ok: false, why: 'disabled'}};
  const proto = this instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
  const setter = Object.getOwnPropertyDescriptor(proto, 'value').set;
  this.focus();
  setter.call(this, value);
  this.dispatchEvent(new Event('input', {{bubbles: true, composed: true}}));
  this.dispatchEvent(new Event('change', {{bubbles: true}}));
  this.blur();
  const norm = (v) => String(v).replace(/[\s-]/g, '').toLowerCase();
  return {{ok: norm(this.value) === norm(value)}};
}}"#
    )
}

/// Still on the origin, still holding the value (loosely, as written).
fn soft_verify_fn() -> String {
    format!(
        r#"function (value, S) {{
  {ORIGIN_OK}
  if (!okOrigin) return {{ok: false, why: 'origin'}};
  const norm = (v) => String(v).replace(/[\s-]/g, '').toLowerCase();
  return {{ok: this.isConnected && norm(this.value) === norm(value)}};
}}"#
    )
}

/// Choose the option whose value or text is one of `candidates`.
fn select_fn() -> String {
    format!(
        r#"function (candidates, S) {{
  {ORIGIN_OK}
  if (!okOrigin) return {{ok: false, why: 'origin'}};
  if (!this.isConnected || this.disabled) return {{ok: false, why: 'detached'}};
  const want = candidates.map(c => String(c).trim().toLowerCase());
  for (const o of Array.from(this.options)) {{
    if (want.includes(o.value.trim().toLowerCase()) || want.includes(o.text.trim().toLowerCase())) {{
      this.value = o.value;
      this.dispatchEvent(new Event('input', {{bubbles: true}}));
      this.dispatchEvent(new Event('change', {{bubbles: true}}));
      return {{ok: true}};
    }}
  }}
  return {{ok: false, why: 'option'}};
}}"#
    )
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// An expiry written the way the field asks (`MM/YY` unless it says more).
fn expiry_text(month: u8, year: u16, max: i64, hint: &str) -> String {
    let yy = year % 100;
    if max == 4 {
        format!("{month:02}{yy:02}")
    } else if max == 7 || hint.contains("yyyy") || hint.contains("jjjj") || hint.contains("aaaa") {
        format!("{month:02}/{year}")
    } else if hint.contains(" / ") {
        format!("{month:02} / {yy:02}")
    } else {
        format!("{month:02}/{yy:02}")
    }
}

/// One planned write: the stamped tag, the field's name for the report,
/// and what goes in (a value, or candidates for a select).
struct Write {
    tag: String,
    field: &'static str,
    value: Value,
    select: bool,
    /// Checked again after the page settled.
    verify: bool,
}

async fn apply(
    session: &Session,
    binding: &Binding,
    world: i64,
    nonce: &str,
    writes: Vec<Write>,
) -> Result<Vec<String>, FillError> {
    let page = checked_origin(session, binding).await?;
    let spec = origin_spec(binding);
    let mut filled: Vec<(String, Write)> = Vec::new();
    for write in writes {
        let field = element(session, world, nonce, &write.tag).await?;
        let function = if write.select {
            select_fn()
        } else {
            soft_write_fn()
        };
        let result = call_on(
            session,
            &field,
            &function,
            &[write.value.clone(), spec.clone()],
        )
        .await?;
        if outcome(&result, &page)? {
            filled.push((field, write));
        } else if write.field == "number" {
            return Err(FillError::NotKept("card number"));
        }
    }
    tokio::time::sleep(SETTLE).await;
    let mut names = Vec::new();
    for (field, write) in filled {
        if write.verify && !write.select {
            let held = call_on(
                session,
                &field,
                &soft_verify_fn(),
                &[write.value.clone(), spec.clone()],
            )
            .await?;
            if !outcome(&held, &page)? {
                if write.field == "number" {
                    return Err(FillError::NotKept("card number"));
                }
                continue;
            }
        }
        if !names.iter().any(|n| n == write.field) {
            names.push(write.field.to_string());
        }
    }
    Ok(names)
}

async fn card_steps(
    session: &Session,
    binding: &Binding,
    card: &Card,
) -> Result<FilledForm, FillError> {
    let page = checked_origin(session, binding).await?;
    let nonce = nonce();
    let world = isolated_world(session).await?;
    let found = eval_in(session, world, &inspect_card(&nonce)).await?;
    let kind = |key: &str| found.get(key).and_then(Value::as_str).map(str::to_string);
    if kind("number").is_none() {
        return Err(FillError::NoField(
            "no card number field on this page. If the card form sits in a payment provider's \
             frame, Oscar cannot fill it: ask the user to enter the card there. Nothing was filled"
                .into(),
        ));
    }
    let mut writes = vec![Write {
        tag: "number".into(),
        field: "number",
        value: json!(card.number.expose()),
        select: false,
        verify: true,
    }];
    if kind("name").is_some() && !card.holder.trim().is_empty() {
        writes.push(Write {
            tag: "name".into(),
            field: "name",
            value: json!(card.holder),
            select: kind("name").as_deref() == Some("select"),
            verify: true,
        });
    }
    let month_name = MONTHS[usize::from(card.exp_month.clamp(1, 12)) - 1];
    if kind("exp").is_some() {
        let max = found.get("exp_max").and_then(Value::as_i64).unwrap_or(-1);
        let hint = found.get("exp_hint").and_then(Value::as_str).unwrap_or("");
        writes.push(Write {
            tag: "exp".into(),
            field: "expiry",
            value: json!(expiry_text(card.exp_month, card.exp_year, max, hint)),
            select: false,
            verify: true,
        });
    }
    if let Some(k) = kind("month") {
        let select = k == "select";
        writes.push(Write {
            tag: "month".into(),
            field: "expiry",
            value: if select {
                json!([
                    format!("{:02}", card.exp_month),
                    card.exp_month.to_string(),
                    month_name,
                    &month_name[..3],
                    format!("{:02} - {month_name}", card.exp_month),
                ])
            } else {
                json!(format!("{:02}", card.exp_month))
            },
            select,
            verify: true,
        });
    }
    if let Some(k) = kind("year") {
        let select = k == "select";
        let short = found.get("year_max").and_then(Value::as_i64) == Some(2);
        writes.push(Write {
            tag: "year".into(),
            field: "expiry",
            value: if select {
                json!([
                    card.exp_year.to_string(),
                    format!("{:02}", card.exp_year % 100)
                ])
            } else if short {
                json!(format!("{:02}", card.exp_year % 100))
            } else {
                json!(card.exp_year.to_string())
            },
            select,
            verify: true,
        });
    }
    if let (Some(_), Some(cvc)) = (kind("csc"), &card.cvc) {
        writes.push(Write {
            tag: "csc".into(),
            field: "cvc",
            value: json!(cvc.expose()),
            select: false,
            verify: true,
        });
    }
    let fields = apply(session, binding, world, &nonce, writes).await?;
    Ok(FilledForm {
        fields,
        origin: page.to_string(),
    })
}

async fn address_steps(
    session: &Session,
    binding: &Binding,
    address: &AddressFields,
) -> Result<FilledForm, FillError> {
    let page = checked_origin(session, binding).await?;
    let nonce = nonce();
    let world = isolated_world(session).await?;
    let found = eval_in(session, world, &inspect_address(&nonce)).await?;
    let found = found.as_object().cloned().unwrap_or_default();
    if found.is_empty() {
        return Err(FillError::NoField(
            "no address fields on this page; nothing was filled".into(),
        ));
    }
    let (given, family) = match address.name.trim().rsplit_once(' ') {
        Some((given, family)) => (given.trim().to_string(), family.trim().to_string()),
        None => (address.name.trim().to_string(), String::new()),
    };
    let street1 = if found.get("street1").and_then(Value::as_str) == Some("textarea")
        && !found.contains_key("street2")
        && !address.street2.trim().is_empty()
    {
        format!("{}\n{}", address.street1, address.street2)
    } else {
        address.street1.clone()
    };
    let values: [(&'static str, &'static str, String); 12] = [
        ("given", "name", given),
        ("family", "name", family),
        ("name", "name", address.name.clone()),
        ("organization", "organization", address.organization.clone()),
        ("street1", "street", street1),
        ("street2", "street", address.street2.clone()),
        ("city", "city", address.city.clone()),
        ("region", "region", address.region.clone()),
        ("postal_code", "postal_code", address.postal_code.clone()),
        ("country", "country", address.country.clone()),
        ("phone", "phone", address.phone.clone()),
        ("email", "email", address.email.clone()),
    ];
    let mut writes = Vec::new();
    for (key, field, value) in values {
        let Some(kind) = found.get(key).and_then(Value::as_str) else {
            continue;
        };
        if value.trim().is_empty() {
            continue;
        }
        let select = kind == "select";
        writes.push(Write {
            tag: format!("addr:{key}"),
            field,
            value: if select {
                json!([value.trim()])
            } else {
                json!(value)
            },
            select,
            verify: true,
        });
    }
    if writes.is_empty() {
        return Err(FillError::NoField(
            "the page's address fields ask for parts this address does not have; nothing was \
             filled"
                .into(),
        ));
    }
    let fields = apply(session, binding, world, &nonce, writes).await?;
    Ok(FilledForm {
        fields,
        origin: page.to_string(),
    })
}

/// The forms of a card number the page or a later read could show.
fn number_forms(number: &str) -> Vec<String> {
    let mut forms = vec![number.to_string()];
    let groups = |sizes: &[usize], sep: &str| {
        let mut out = Vec::new();
        let mut at = 0;
        for size in sizes {
            if at >= number.len() {
                break;
            }
            let end = (at + size).min(number.len());
            out.push(&number[at..end]);
            at = end;
        }
        if at < number.len() {
            out.push(&number[at..]);
        }
        out.join(sep)
    };
    let sizes: &[usize] = if number.len() == 15 {
        &[4, 6, 5]
    } else {
        &[4, 4, 4, 4, 3]
    };
    for sep in [" ", "-"] {
        forms.push(groups(sizes, sep));
    }
    forms
}

impl BrowserTool {
    /// Fill a saved card into the named session's page. Refuses unless the
    /// page origin is allowed by `binding`. Never submits. Afterwards the
    /// number and code are scrubbed from the session's outputs and
    /// screenshots are refused in it.
    pub async fn fill_card_in(
        &self,
        name: &str,
        binding: &Binding,
        card: &Card,
    ) -> Result<FilledForm, FillError> {
        let slot = self.existing(name).ok_or(FillError::NoPage)?;
        let mut guard = slot.session.lock().await;
        live(&guard)?;
        if let Some(session) = guard.as_mut() {
            // From here on the page may show the number.
            session.card_filled = true;
            for form in number_forms(card.number.expose()) {
                oscar_core::register_secret(&form);
                session.sensitive.push(Secret::new(form));
            }
            if let Some(cvc) = &card.cvc {
                session.sensitive.push(cvc.clone());
            }
        }
        let session = live(&guard)?;
        let result = tokio::time::timeout(FILL_BUDGET, card_steps(session, binding, card))
            .await
            .unwrap_or_else(|_| Err(FillError::Failed("the page did not respond in time".into())));
        cleanup(session).await;
        slot.touch();
        result
    }

    /// Fill a saved address into the named session's page, under the same
    /// origin rule. Never submits.
    pub async fn fill_address_in(
        &self,
        name: &str,
        binding: &Binding,
        address: &AddressFields,
    ) -> Result<FilledForm, FillError> {
        let slot = self.existing(name).ok_or(FillError::NoPage)?;
        let guard = slot.session.lock().await;
        let session = live(&guard)?;
        let result = tokio::time::timeout(FILL_BUDGET, address_steps(session, binding, address))
            .await
            .unwrap_or_else(|_| Err(FillError::Failed("the page did not respond in time".into())));
        cleanup(session).await;
        slot.touch();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_never_enter_script_text() {
        for f in [soft_write_fn(), soft_verify_fn()] {
            assert!(f.starts_with("function (value, S)"), "{f}");
        }
        assert!(select_fn().starts_with("function (candidates, S)"));
        let card = inspect_card("abc");
        assert!(card.contains("cc-number") && !card.contains("4242"));
        assert!(inspect_address("abc").contains("postal-code"));
    }

    #[test]
    fn expiry_and_number_forms() {
        assert_eq!(expiry_text(4, 2030, -1, ""), "04/30");
        assert_eq!(expiry_text(4, 2030, 4, ""), "0430");
        assert_eq!(expiry_text(4, 2030, 7, ""), "04/2030");
        assert_eq!(expiry_text(4, 2030, -1, "mm / yy"), "04 / 30");
        assert_eq!(expiry_text(12, 2031, -1, "mm/yyyy"), "12/2031");
        assert_eq!(
            number_forms("4242424242424242"),
            vec![
                "4242424242424242",
                "4242 4242 4242 4242",
                "4242-4242-4242-4242"
            ]
        );
        assert_eq!(number_forms("378282246310005")[1], "3782 822463 10005");
    }
}
