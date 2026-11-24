//! The 1Password, Bitwarden and command backends, against fake executables.
//! No real password manager and no network.

use oscar_core::Secret;
use oscar_vault::{
    BackendKind, Binding, BitwardenConfig, CommandConfig, NewLogin, OnePasswordConfig, Origin,
    SecretRef, Source, TwoFactor, Vault, VaultConfig,
};
use std::path::{Path, PathBuf};

struct TempDir(oscar_testkit::TempDir);

impl TempDir {
    fn new(tag: &str) -> Self {
        Self(oscar_testkit::TempDir::new(&format!("vault-backend-{tag}")))
    }
}

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    // Written by another process, so a child this test process starts at
    // the same moment cannot hold it open (ETXTBSY when it runs).
    oscar_testkit::write_executable(&path, format!("#!/bin/sh\n{body}"));
    path
}

fn config(dir: &Path) -> VaultConfig {
    VaultConfig::local(dir.join("vault"), None)
}

const FAKE_OP: &str = r#"
echo "$*" >> "$(dirname "$0")/op.log"
case "$1" in
  item)
    if [ "$2" = "list" ]; then
      cat <<'JSON'
[{"id":"abcd1234","title":"GitHub","vault":{"id":"vault01","name":"Private"},"additional_information":"octo@example.com","urls":[{"label":"website","primary":true,"href":"https://github.com/login"},{"href":"https://github.com/"}]},
 {"id":"wifi","title":"Wifi","vault":{"id":"vault01"},"urls":[]},
 {"id":"legacy","title":"Legacy","vault":{"id":"vault01"},"urls":[{"href":"http://legacy.example.com/"}]}]
JSON
    elif [ "$2" = "get" ] && [ "$3" = "abcd1234" ]; then
      echo 123456
    else
      echo "[ERROR] 2026/11/22 item not found" >&2; exit 1
    fi ;;
  read)
    if [ "$2" = "op://vault01/abcd1234/password" ]; then printf 'op-secret-pw\n'
    else echo "[ERROR] could not read secret" >&2; exit 1; fi ;;
  *) echo "[ERROR] unknown command" >&2; exit 1 ;;
esac
"#;

#[tokio::test]
async fn onepassword_lists_logins_and_resolves_secrets() {
    let dir = TempDir::new("op");
    let op = script(&dir.0, "op", FAKE_OP);
    let mut cfg = config(&dir.0);
    cfg.onepassword = Some(OnePasswordConfig {
        program: op.display().to_string(),
        account: Some("team.1password.com".into()),
    });
    let vault = Vault::new(cfg);
    assert!(vault.usable(), "a configured backend is enough");

    let listing = vault.list().await;
    assert!(listing.problems.is_empty(), "{:?}", listing.problems);
    assert_eq!(
        listing.logins.len(),
        1,
        "items without an https site are left out"
    );
    let gh = &listing.logins[0];
    assert_eq!(gh.handle, "op:abcd1234");
    assert_eq!(
        gh.sites(),
        vec!["https://github.com"],
        "duplicate URLs fold"
    );
    assert_eq!(gh.username, "octo@example.com");
    assert_eq!(gh.source, Source::External(BackendKind::OnePassword));
    assert_eq!(gh.two_factor, TwoFactor::Unknown);
    assert!(
        gh.binding_for(&Origin::of_page("https://github.com/x").unwrap())
            .is_some()
    );
    assert!(
        gh.binding_for(&Origin::of_page("https://gist.github.com/").unwrap())
            .is_none()
    );

    assert_eq!(
        vault.password("op:abcd1234").await.unwrap().expose(),
        "op-secret-pw"
    );
    assert_eq!(vault.code("op:abcd1234").await.unwrap().expose(), "123456");
    assert_eq!(
        vault.get("op:abcd1234").await.unwrap().username,
        "octo@example.com"
    );
    assert!(vault.password("op:nothere").await.is_err());

    let log = std::fs::read_to_string(dir.0.join("op.log")).unwrap();
    assert!(log.contains("--account team.1password.com"), "{log}");
    assert!(
        log.contains("item get abcd1234 --vault vault01 --otp"),
        "{log}"
    );
}

#[tokio::test]
async fn onepassword_errors_are_reported_without_secrets() {
    let dir = TempDir::new("op-err");
    let op = script(
        &dir.0,
        "op",
        "echo 'You are not currently signed in. token sk-live-abcdefghijklmnop1234' >&2; exit 6\n",
    );
    let mut cfg = config(&dir.0);
    cfg.onepassword = Some(OnePasswordConfig {
        program: op.display().to_string(),
        account: None,
    });
    let vault = Vault::new(cfg);
    let listing = vault.list().await;
    assert!(listing.logins.is_empty());
    let problem = listing.problems.join("\n");
    assert!(
        problem.contains("1Password") && problem.contains("not currently signed in"),
        "{problem}"
    );
    assert!(problem.contains("exit status 6"), "{problem}");
    assert!(
        !problem.contains("abcdefghijklmnop1234"),
        "stderr is redacted: {problem}"
    );

    let mut missing = config(&dir.0);
    missing.onepassword = Some(OnePasswordConfig {
        program: dir.0.join("no-such-op").display().to_string(),
        account: None,
    });
    let problem = Vault::new(missing).list().await.problems.join("\n");
    assert!(problem.contains("was not found"), "{problem}");
}

const FAKE_BW: &str = r#"
case "$1" in
  list)
    cat <<'JSON'
[{"object":"item","id":"bw-item-1","type":1,"name":"Example","login":{"username":"bee","password":"bw-list-password-zzz","totp":"JBSWY3DPEHPK3PXP","uris":[{"match":null,"uri":"https://example.com/signin"},{"match":4,"uri":"^https://.*"}]}},
 {"object":"item","id":"bw-card","type":3,"name":"Card","card":{"number":"4111111111111111"}},
 {"object":"item","id":"bw-item-2","type":1,"name":"Nowhere","login":{"username":"x","password":"p","uris":[{"match":5,"uri":"https://never.example"}]}}]
JSON
    ;;
  get)
    if [ "$2" = "password" ] && [ "$3" = "bw-item-1" ]; then printf 'bw-secret-pw'
    elif [ "$2" = "totp" ] && [ "$3" = "bw-item-1" ]; then echo 654321
    elif [ "$2" = "password" ] && [ "$3" = "Intranet" ]; then echo linked-bw-pw
    else echo "Not found." >&2; exit 1; fi ;;
  *) echo "Vault is locked." >&2; exit 1 ;;
esac
"#;

#[tokio::test]
async fn bitwarden_lists_logins_and_never_keeps_listed_passwords() {
    let dir = TempDir::new("bw");
    let bw = script(&dir.0, "bw", FAKE_BW);
    let mut cfg = config(&dir.0);
    cfg.bitwarden = Some(BitwardenConfig {
        program: bw.display().to_string(),
    });
    let vault = Vault::new(cfg);
    let listing = vault.list().await;
    assert!(listing.problems.is_empty(), "{:?}", listing.problems);
    assert_eq!(listing.logins.len(), 1, "{listing:?}");
    let item = &listing.logins[0];
    assert_eq!(item.handle, "bw:bw-item-1");
    assert_eq!(item.sites(), vec!["https://example.com"]);
    assert_eq!(item.two_factor, TwoFactor::Saved);
    assert_eq!(item.label.as_deref(), Some("Example"));
    let shown = format!("{listing:?}");
    assert!(
        !shown.contains("bw-list-password-zzz") && !shown.contains("JBSWY3DP"),
        "{shown}"
    );

    assert_eq!(
        vault.password("bw:bw-item-1").await.unwrap().expose(),
        "bw-secret-pw"
    );
    assert_eq!(vault.code("bw:bw-item-1").await.unwrap().expose(), "654321");

    // A login saved locally, its password linked to a Bitwarden item.
    vault
        .save(NewLogin {
            binding: Binding::exact(Origin::parse("https://intranet.example").unwrap()),
            username: "me".into(),
            password: Secret::new(""),
            totp: None,
            notes: None,
            linked: Some(SecretRef::parse("bw:Intranet").unwrap()),
            handle: None,
        })
        .await
        .unwrap();
    assert_eq!(
        vault.password("intranet.example").await.unwrap().expose(),
        "linked-bw-pw"
    );
}

#[tokio::test]
async fn a_command_prints_the_secret_for_a_reference() {
    let dir = TempDir::new("cmd");
    let helper = script(
        &dir.0,
        "helper",
        r#"
echo "stderr may hold secrets: zebra-stderr" >&2
last=""
for a in "$@"; do last="$a"; done
if [ "$last" = "broken" ]; then exit 3; fi
printf 'cmd-secret-for-%s-%s\n' "$last" "$1"
"#,
    );
    let mut cfg = config(&dir.0);
    cfg.command = Some(CommandConfig {
        argv: vec![helper.display().to_string(), "--from-config".into()],
    });
    let vault = Vault::new(cfg);
    assert!(vault.usable());
    for (handle, reference) in [("intranet", "cmd:web/intranet"), ("broken", "cmd:broken")] {
        vault
            .save(NewLogin {
                binding: Binding::exact(
                    Origin::parse(&format!("https://{handle}.example")).unwrap(),
                ),
                username: "me".into(),
                password: Secret::new(""),
                totp: None,
                notes: None,
                linked: Some(SecretRef::parse(reference).unwrap()),
                handle: Some(handle.into()),
            })
            .await
            .unwrap();
    }
    let listing = vault.list().await;
    assert_eq!(
        listing.logins[0].source,
        Source::Linked(BackendKind::Command)
    );
    assert_eq!(
        vault.password("intranet").await.unwrap().expose(),
        "cmd-secret-for-web/intranet---from-config"
    );
    let err = vault.password("broken").await.unwrap_err().to_string();
    assert!(err.contains("exit status 3"), "{err}");
    assert!(
        !err.contains("zebra"),
        "a command's stderr is discarded: {err}"
    );

    // Without vault_command the linked password cannot be resolved.
    let without = Vault::new(config(&dir.0));
    let err = without.password("intranet").await.unwrap_err().to_string();
    assert!(err.contains("vault_command"), "{err}");
}

/// A fake `bws`: logs its arguments and whether it got a token, answers
/// `secret get <id> --output json` like the real CLI (a secret object).
const FAKE_BWS: &str = r#"
dir="$(dirname "$0")"
echo "$*" >> "$dir/bws.log"
if [ -n "$BWS_ACCESS_TOKEN" ]; then echo "token:$BWS_ACCESS_TOKEN" >> "$dir/bws.env"; fi
if [ -n "$BWS_SERVER_URL" ]; then echo "server:$BWS_SERVER_URL" >> "$dir/bws.env"; fi
echo "stderr may hold secrets: zebra-bws" >&2
if [ "$1 $2" != "secret get" ] || [ "$4 $5" != "--output json" ]; then exit 2; fi
case "$3" in
  be8e0ad8-d545-4017-a55a-b02f014d4158)
    cat <<'JSON'
{
  "object": "secret",
  "id": "be8e0ad8-d545-4017-a55a-b02f014d4158",
  "organizationId": "10e8cbfa-7bd2-4361-bd6f-b02e013f9c41",
  "projectId": "e325ea69-a3ab-4dff-836f-b02e013fe530",
  "key": "INTRANET_PW",
  "value": "bws-secret-pw",
  "note": "",
  "creationDate": "2026-11-01T12:00:00.000Z",
  "revisionDate": "2026-11-01T12:00:00.000Z"
}
JSON
    ;;
  0b7a1a7e-0000-4000-8000-00000000c0de)
    printf '\033[1;32m{"object":"secret","id":"0b7a1a7e","value":"coloured-pw"}\033[0m\n' ;;
  11111111-2222-4333-8444-555555555555) echo '{"object":"secret","id":"x"}' ;;
  *) echo "Error: Resource not found" >&2; exit 1 ;;
esac
"#;

#[tokio::test]
async fn bitwarden_secrets_manager_supplies_linked_passwords_and_references() {
    let dir = TempDir::new("bws");
    let bws = script(&dir.0, "bws", FAKE_BWS);
    let token = "0.48c78342-1635-48a6-accd-afbe01336365.C0tMmQqHnAp1h0gL8bngprlPOYutt0:B3h5D+YgLvFiQhWkIq6Bow==";
    let get = |name: &str| match name {
        "OSCAR_VAULT_BWS" => Some(bws.display().to_string()),
        "BWS_ACCESS_TOKEN" => Some(token.to_string()),
        "BWS_SERVER_URL" => Some("https://bws.example.test".to_string()),
        _ => None,
    };
    let mut cfg = VaultConfig::from_lookup(&dir.0, &get);
    assert!(cfg.bws);
    assert!(cfg.backends().contains(&BackendKind::BitwardenSecrets));
    // The token never shows in a config's Debug output.
    let shown = format!("{cfg:?}");
    assert!(!shown.contains("C0tMmQ"), "{shown}");
    assert!(shown.contains("AccessToken(***)"), "{shown}");
    cfg.dir = dir.0.join("vault");
    let vault = Vault::new(cfg);
    for (handle, reference) in [
        ("intranet", "bws:be8e0ad8-d545-4017-a55a-b02f014d4158"),
        ("coloured", "bws://0b7a1a7e-0000-4000-8000-00000000c0de"),
        ("empty", "bws:11111111-2222-4333-8444-555555555555"),
        ("missing", "bws:deadbeef-0000-4000-8000-000000000000"),
    ] {
        vault
            .save(NewLogin {
                binding: Binding::exact(
                    Origin::parse(&format!("https://{handle}.example")).unwrap(),
                ),
                username: "me".into(),
                password: Secret::new(""),
                totp: None,
                notes: None,
                linked: Some(SecretRef::parse(reference).unwrap()),
                handle: Some(handle.into()),
            })
            .await
            .unwrap();
    }
    let listing = vault.list().await;
    assert_eq!(listing.logins.len(), 4);
    assert!(
        listing
            .logins
            .iter()
            .all(|l| l.source == Source::Linked(BackendKind::BitwardenSecrets))
    );
    assert_eq!(
        vault.password("intranet").await.unwrap().expose(),
        "bws-secret-pw"
    );
    assert_eq!(
        vault.password("coloured").await.unwrap().expose(),
        "coloured-pw"
    );
    let err = vault.password("empty").await.unwrap_err().to_string();
    assert_eq!(err, "Bitwarden Secrets Manager: the secret has no value");
    let err = vault.password("missing").await.unwrap_err().to_string();
    assert!(err.contains("exit status 1"), "{err}");
    assert!(!err.contains("zebra"), "stderr is discarded: {err}");
    assert!(!err.contains("deadbeef"), "never the reference: {err}");

    // The token and server travel in the child's environment, never on
    // its command line.
    let log = std::fs::read_to_string(dir.0.join("bws.log")).unwrap();
    assert!(
        log.contains("secret get be8e0ad8-d545-4017-a55a-b02f014d4158 --output json"),
        "{log}"
    );
    assert!(!log.contains("C0tMmQ"), "{log}");
    let env = std::fs::read_to_string(dir.0.join("bws.env")).unwrap();
    assert!(env.contains(&format!("token:{token}")), "{env}");
    assert!(env.contains("server:https://bws.example.test"), "{env}");

    // The same secret as an API-key reference.
    let reference = oscar_vault::Reference::parse("bws://be8e0ad8-d545-4017-a55a-b02f014d4158")
        .unwrap()
        .unwrap();
    assert_eq!(reference.kind(), BackendKind::BitwardenSecrets);
    let programs = oscar_vault::Programs::from_lookup(&get);
    assert_eq!(
        oscar_vault::resolve_reference(&reference, &programs)
            .unwrap()
            .expose(),
        "bws-secret-pw"
    );
}
