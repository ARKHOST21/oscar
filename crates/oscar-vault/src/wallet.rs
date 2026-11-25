//! Payment cards and addresses: filled into checkout forms the way logins
//! are, without the model seeing them.
//!
//! Each is bound to the sites it may be filled on (exact origins, like a
//! login). A card number and its security code are [`Secret`]s; `Debug`
//! shows the brand and the last four digits only, and nothing here prints
//! more. What the model may see is [`CardMeta`] / [`AddressMeta`]: a handle,
//! a label, the brand or the country, and the sites.

use crate::origin::{Binding, Origin};
use oscar_core::Secret;
use std::fmt;

/// A card's network, from the number's first digits.
pub fn brand(number: &str) -> &'static str {
    let digits: String = number.chars().filter(char::is_ascii_digit).collect();
    let prefix = |n: usize| digits.get(..n).and_then(|p| p.parse::<u32>().ok());
    if digits.starts_with('4') {
        "Visa"
    } else if prefix(2).is_some_and(|p| (51..=55).contains(&p))
        || prefix(4).is_some_and(|p| (2221..=2720).contains(&p))
    {
        "Mastercard"
    } else if prefix(2).is_some_and(|p| p == 34 || p == 37) {
        "American Express"
    } else if digits.starts_with("6011")
        || digits.starts_with("65")
        || prefix(3).is_some_and(|p| (644..=649).contains(&p))
    {
        "Discover"
    } else if prefix(4).is_some_and(|p| (3528..=3589).contains(&p)) {
        "JCB"
    } else if digits.starts_with("62") {
        "UnionPay"
    } else {
        "card"
    }
}

/// The Luhn check digit test card numbers pass.
pub fn luhn_ok(digits: &str) -> bool {
    let mut sum = 0u32;
    for (i, c) in digits.chars().rev().enumerate() {
        let Some(mut d) = c.to_digit(10) else {
            return false;
        };
        if i % 2 == 1 {
            d *= 2;
            if d > 9 {
                d -= 9;
            }
        }
        sum += d;
    }
    sum.is_multiple_of(10)
}

/// A card number as typed (spaces and dashes allowed): 12 to 19 digits that
/// pass the Luhn check.
pub fn parse_number(text: &str) -> Result<Secret, String> {
    let digits: String = text.chars().filter(|c| !matches!(c, ' ' | '-')).collect();
    if !(12..=19).contains(&digits.len()) || !digits.chars().all(|c| c.is_ascii_digit()) {
        return Err("a card number is 12 to 19 digits".into());
    }
    if !luhn_ok(&digits) {
        return Err("that card number does not check out (a digit may be mistyped)".into());
    }
    Ok(Secret::new(digits))
}

/// An expiry as typed: `MM/YY`, `MM/YYYY`, `MM-YY`, `MMYY`.
pub fn parse_expiry(text: &str) -> Result<(u8, u16), String> {
    let text = text.trim();
    let (month, year) = match text.split_once(['/', '-', ' ']) {
        Some((m, y)) => (m.trim(), y.trim()),
        None if text.len() == 4 && text.is_char_boundary(2) => (&text[..2], &text[2..]),
        None => return Err("give the expiry as MM/YY".into()),
    };
    let month: u8 = month
        .parse()
        .ok()
        .filter(|m| (1..=12).contains(m))
        .ok_or("the month is 01 to 12")?;
    let year: u16 = match year.len() {
        2 => 2000 + year.parse::<u16>().map_err(|_| "the year is YY or YYYY")?,
        4 => year.parse().map_err(|_| "the year is YY or YYYY")?,
        _ => return Err("the year is YY or YYYY".into()),
    };
    if !(2000..=2100).contains(&year) {
        return Err("the year is not plausible".into());
    }
    Ok((month, year))
}

/// A security code: 3 or 4 digits.
pub fn parse_cvc(text: &str) -> Result<Secret, String> {
    let text = text.trim();
    if !(3..=4).contains(&text.len()) || !text.chars().all(|c| c.is_ascii_digit()) {
        return Err("the security code is 3 or 4 digits".into());
    }
    Ok(Secret::new(text))
}

/// A saved payment card.
pub struct Card {
    pub handle: String,
    pub bindings: Vec<Binding>,
    pub label: Option<String>,
    /// The name printed on the card (may be empty).
    pub holder: String,
    /// Digits only.
    pub number: Secret,
    pub exp_month: u8,
    pub exp_year: u16,
    pub cvc: Option<Secret>,
    pub created: String,
    pub updated: String,
}

impl Card {
    pub fn brand(&self) -> &'static str {
        brand(self.number.expose())
    }

    /// The last four digits (what people recognise a card by).
    pub fn last4(&self) -> String {
        let n = self.number.expose();
        n.get(n.len().saturating_sub(4)..).unwrap_or("").to_string()
    }

    pub fn meta(&self) -> CardMeta {
        CardMeta {
            handle: self.handle.clone(),
            bindings: self.bindings.clone(),
            label: self.label.clone(),
            brand: self.brand(),
            last4: self.last4(),
            exp_month: self.exp_month,
            exp_year: self.exp_year,
            has_cvc: self.cvc.is_some(),
        }
    }
}

impl fmt::Debug for Card {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Card")
            .field("handle", &self.handle)
            .field("brand", &self.brand())
            .field("last4", &self.last4())
            .field("number", &"***")
            .field("cvc", &self.cvc.as_ref().map(|_| "***"))
            .finish_non_exhaustive()
    }
}

/// What a new card is made of.
pub struct NewCard {
    pub bindings: Vec<Binding>,
    pub label: Option<String>,
    pub holder: String,
    pub number: Secret,
    pub exp_month: u8,
    pub exp_year: u16,
    pub cvc: Option<Secret>,
    pub handle: Option<String>,
}

impl fmt::Debug for NewCard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewCard")
            .field("brand", &brand(self.number.expose()))
            .field("handle", &self.handle)
            .finish_non_exhaustive()
    }
}

/// A card without its secrets. `last4` and the expiry are for the person
/// (the CLI); the model is shown the brand, label and sites only.
#[derive(Clone, Debug)]
pub struct CardMeta {
    pub handle: String,
    pub bindings: Vec<Binding>,
    pub label: Option<String>,
    pub brand: &'static str,
    pub last4: String,
    pub exp_month: u8,
    pub exp_year: u16,
    pub has_cvc: bool,
}

impl CardMeta {
    pub fn binding_for(&self, page: &Origin) -> Option<&Binding> {
        self.bindings.iter().find(|b| b.allows(page))
    }

    pub fn sites(&self) -> Vec<String> {
        self.bindings.iter().map(Binding::describe).collect()
    }
}

/// A saved postal address (with the phone and email checkout forms ask
/// for). Kept encrypted like everything in the vault.
#[derive(Clone, Default)]
pub struct Address {
    pub handle: String,
    pub bindings: Vec<Binding>,
    pub label: Option<String>,
    pub fields: AddressFields,
    pub created: String,
    pub updated: String,
}

/// The parts of an address. Empty means not given.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct AddressFields {
    pub name: String,
    pub organization: String,
    pub street1: String,
    pub street2: String,
    pub city: String,
    /// State, province or county.
    pub region: String,
    pub postal_code: String,
    /// An ISO 3166 code (`DE`) or a name.
    pub country: String,
    pub phone: String,
    pub email: String,
}

impl AddressFields {
    /// The fields by the names the fill script uses, non-empty ones only.
    pub fn named(&self) -> Vec<(&'static str, &str)> {
        [
            ("name", self.name.as_str()),
            ("organization", self.organization.as_str()),
            ("street1", self.street1.as_str()),
            ("street2", self.street2.as_str()),
            ("city", self.city.as_str()),
            ("region", self.region.as_str()),
            ("postal_code", self.postal_code.as_str()),
            ("country", self.country.as_str()),
            ("phone", self.phone.as_str()),
            ("email", self.email.as_str()),
        ]
        .into_iter()
        .filter(|(_, v)| !v.trim().is_empty())
        .collect()
    }

    pub fn check(&self) -> Result<(), String> {
        let all = self.named();
        if all.iter().any(|(_, v)| v.chars().any(char::is_control)) {
            return Err("an address field has control characters".into());
        }
        if all.iter().any(|(_, v)| v.chars().count() > 200) {
            return Err("an address field is longer than 200 characters".into());
        }
        if self.name.trim().is_empty() && self.street1.trim().is_empty() {
            return Err("an address needs at least a name or a street".into());
        }
        Ok(())
    }
}

impl fmt::Debug for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Address")
            .field("handle", &self.handle)
            .field("country", &self.fields.country)
            .finish_non_exhaustive()
    }
}

impl Address {
    pub fn meta(&self) -> AddressMeta {
        AddressMeta {
            handle: self.handle.clone(),
            bindings: self.bindings.clone(),
            label: self.label.clone(),
            country: self.fields.country.clone(),
            city: self.fields.city.clone(),
        }
    }
}

/// What a new address is made of.
pub struct NewAddress {
    pub bindings: Vec<Binding>,
    pub label: Option<String>,
    pub fields: AddressFields,
    pub handle: Option<String>,
}

/// An address as listed: the model sees the handle, label, country and
/// sites; the city is for the person.
#[derive(Clone, Debug)]
pub struct AddressMeta {
    pub handle: String,
    pub bindings: Vec<Binding>,
    pub label: Option<String>,
    pub country: String,
    pub city: String,
}

impl AddressMeta {
    pub fn binding_for(&self, page: &Origin) -> Option<&Binding> {
        self.bindings.iter().find(|b| b.allows(page))
    }

    pub fn sites(&self) -> Vec<String> {
        self.bindings.iter().map(Binding::describe).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_expiry_with_a_multi_byte_letter_is_refused_not_a_panic() {
        assert!(parse_expiry("aéb").is_err());
        assert!(parse_expiry("1é2").is_err());
    }

    #[test]
    fn numbers_expiries_and_codes() {
        assert_eq!(
            parse_number("4242 4242 4242 4242").unwrap().expose(),
            "4242424242424242"
        );
        assert!(parse_number("4242 4242 4242 4241").is_err(), "Luhn");
        assert!(parse_number("1234").is_err());
        assert!(parse_number("4242-4242-abcd-4242").is_err());
        assert_eq!(brand("4242424242424242"), "Visa");
        assert_eq!(brand("5555555555554444"), "Mastercard");
        assert_eq!(brand("2223003122003222"), "Mastercard");
        assert_eq!(brand("378282246310005"), "American Express");
        assert_eq!(brand("6011111111111117"), "Discover");
        assert_eq!(brand("9999"), "card");
        assert_eq!(parse_expiry("04/29").unwrap(), (4, 2029));
        assert_eq!(parse_expiry("12/2031").unwrap(), (12, 2031));
        assert_eq!(parse_expiry("0730").unwrap(), (7, 2030));
        assert!(parse_expiry("13/29").is_err());
        assert!(parse_expiry("soon").is_err());
        assert_eq!(parse_cvc(" 123 ").unwrap().expose(), "123");
        assert!(parse_cvc("12").is_err() && parse_cvc("12a").is_err());
    }

    #[test]
    fn debug_never_shows_the_number() {
        let card = Card {
            handle: "visa".into(),
            bindings: vec![Binding::exact(
                Origin::parse("https://shop.example").unwrap(),
            )],
            label: None,
            holder: "A B".into(),
            number: Secret::new("4242424242424242"),
            exp_month: 1,
            exp_year: 2030,
            cvc: Some(Secret::new("987")),
            created: String::new(),
            updated: String::new(),
        };
        let shown = format!("{card:?} {:?}", card.meta());
        assert!(
            !shown.contains("424242424242") && !shown.contains("987"),
            "{shown}"
        );
        assert!(shown.contains("4242") && shown.contains("Visa"));
        let mut fields = AddressFields::default();
        assert!(fields.check().is_err());
        fields.street1 = "1 Main St".into();
        assert!(fields.check().is_ok());
        assert_eq!(fields.named(), vec![("street1", "1 Main St")]);
    }
}
