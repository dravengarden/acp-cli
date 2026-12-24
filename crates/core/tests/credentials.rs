//! Tokens: where they may go, and what happens to them when a server changes.

use std::fs;
use std::os::unix::fs::PermissionsExt as _;

use acp_cli_core::credentials::{Secret, origin};
use acp_cli_core::servers::{Server, Store, Target, Token};

const ORIGIN: &str = "wss://example.com";

fn store() -> (tempfile::TempDir, Store) {
    let home = tempfile::tempdir().unwrap();
    let store = Store::new(home.path().join("config"), home.path().join("state"));
    (home, store)
}

fn server(name: &str, address: &str) -> Server {
    Server { name: name.into(), target: Target::Url(address.into()) }
}

fn secret(text: &str) -> Secret {
    Secret::new(text).unwrap()
}

#[test]
fn a_token_goes_only_to_safe_addresses() {
    for (address, wanted) in [
        ("wss://example.com/acp?x=1", "wss://example.com"),
        ("wss://EXAMPLE.com:443/", "wss://example.com"),
        ("wss://example.com:8443/acp", "wss://example.com:8443"),
        ("ws://127.0.0.1:80/acp", "ws://127.0.0.1"),
        ("ws://[::1]:8787/acp", "ws://[::1]:8787"),
        ("ws://localhost:8787/acp", "ws://localhost:8787"),
    ] {
        assert_eq!(origin(address).as_deref(), Ok(wanted), "{address}");
    }
    for address in [
        "ws://example.com/acp",
        "ws://localhost.example.com/acp",
        "ws://127.0.0.1.example.com/acp",
        "ws://10.0.0.1/acp",
        "https://example.com/acp",
        "wss://me:password@example.com/acp",
        "wss://me@example.com/acp",
        "wss://",
        "file:///etc/passwd",
    ] {
        assert!(origin(address).is_err(), "{address}");
        assert!(Target::parse(address).is_err(), "{address}");
    }
}

#[test]
fn a_secret_is_one_word_and_not_printed() {
    assert_eq!(secret(" token\n").expose(), "token");
    for text in ["", " \n", "two words", "line\nbreak", "ünïcode"] {
        let refused = Secret::new(text).unwrap_err();
        assert!(text.trim().is_empty() || !refused.contains(text));
    }
    assert!(!format!("{:?}", Some(secret("token-1"))).contains("token-1"));
}

#[test]
fn a_token_follows_its_server_but_not_to_another_origin() {
    let (home, store) = store();
    store.save(None, &server("a", "wss://example.com/acp")).unwrap();
    assert_eq!(store.token("a", ORIGIN).unwrap(), Token::Saved(None));
    store.log_in("a", ORIGIN, &secret("one")).unwrap();
    let file = home.path().join("state/credentials.json");
    assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    // Also if somebody has opened it up.
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    store.save(Some("a"), &server("b", "wss://example.com/other")).unwrap();
    assert_eq!(store.token("b", ORIGIN).unwrap(), Token::Saved(Some(secret("one"))));
    assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);

    store.save(Some("b"), &server("b", "wss://example.net/acp")).unwrap();
    assert!(store.token("b", ORIGIN).is_err(), "the server is not there any more");
    assert_eq!(store.token("b", "wss://example.net").unwrap(), Token::Saved(None));
    assert!(store.log_in("b", ORIGIN, &secret("late")).is_err());

    store.log_in("b", "wss://example.net", &secret("two")).unwrap();
    store.remove("b").unwrap();
    assert!(!fs::read_to_string(&file).unwrap().contains("two"));
    assert!(store.log_in("b", "wss://example.net", &secret("late")).is_err(), "a login that ends after the removal");
    store.save(None, &server("b", "wss://example.net/acp")).unwrap();
    assert_eq!(store.token("b", "wss://example.net").unwrap(), Token::Saved(None));
    assert!(!store.log_out("b").unwrap());
}

#[test]
fn the_configuration_can_say_where_the_token_is() {
    let (home, store) = store();
    fs::create_dir_all(home.path().join("config")).unwrap();
    let write = |fields: &str| {
        let text = format!("[servers.a]\nurl = \"wss://example.com/acp\"\n{fields}\n");
        fs::write(store.config_file(), text).unwrap();
    };
    write("token_env = \"ACP_CLI_NO_SUCH_VARIABLE\"");
    let name = "ACP_CLI_NO_SUCH_VARIABLE".to_owned();
    assert_eq!(store.token("a", ORIGIN).unwrap(), Token::Variable { name, value: None });
    write("token_env = \"CARGO_PKG_NAME\"");
    assert!(
        matches!(store.token("a", ORIGIN).unwrap(), Token::Variable { value: Some(v), .. } if v == secret("acp-cli-core"))
    );
    write("token_env = \"A\"\ntoken_command = [\"b\"]");
    assert!(store.token("a", ORIGIN).is_err());
    write("token_command = [\"pass\", \"show\", \"a\"]");
    assert_eq!(store.token("a", ORIGIN).unwrap(), Token::Command(["pass", "show", "a"].map(String::from).into()));

    store.save(Some("a"), &server("a", "wss://example.com/new")).unwrap();
    assert!(matches!(store.token("a", ORIGIN).unwrap(), Token::Command(_)));
    store.save(Some("a"), &server("a", "wss://example.net/acp")).unwrap();
    assert_eq!(store.token("a", "wss://example.net").unwrap(), Token::Saved(None), "the command was for the old one");
}

#[test]
fn a_file_that_is_broken_is_left_alone() {
    let (home, store) = store();
    store.save(None, &server("a", "wss://example.com/acp")).unwrap();
    let file = home.path().join("state/credentials.json");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, "{\"a\": {\"token\": \"half-a-tok").unwrap();
    for error in [store.token("a", ORIGIN).unwrap_err(), store.log_in("a", ORIGIN, &secret("new")).unwrap_err()] {
        let error = error.to_string();
        assert!(error.contains("credentials.json") && !error.contains("half-a-tok"), "{error}");
    }
    assert!(fs::read_to_string(&file).unwrap().contains("half-a-tok"));
}

#[test]
fn a_token_that_an_interrupted_change_left_is_not_used() {
    let (home, store) = store();
    let leave = |name: &str| {
        let text = format!("{{\"{name}\": {{\"origin\": \"{ORIGIN}\", \"token\": \"left\"}}}}");
        fs::create_dir_all(home.path().join("state")).unwrap();
        fs::write(home.path().join("state/credentials.json"), text).unwrap();
    };
    leave("a");
    store.save(None, &server("a", "wss://example.com/acp")).unwrap();
    assert_eq!(store.token("a", ORIGIN).unwrap(), Token::Saved(None));

    leave("b");
    store.save(Some("a"), &server("b", "wss://example.com/acp")).unwrap();
    assert_eq!(store.token("b", ORIGIN).unwrap(), Token::Saved(None));

    // A program has none, so that a token under its name is not its own.
    store.save(None, &Server { name: "c".into(), target: Target::Command(vec!["c".into()]) }).unwrap();
    leave("c");
    store.save(Some("c"), &server("c", "wss://example.com/acp")).unwrap();
    assert_eq!(store.token("c", ORIGIN).unwrap(), Token::Saved(None));

    // A name that is taken keeps its token.
    store.log_in("b", ORIGIN, &secret("mine")).unwrap();
    assert!(store.save(Some("c"), &server("b", "wss://example.com/acp")).is_err());
    assert_eq!(store.token("b", ORIGIN).unwrap(), Token::Saved(Some(secret("mine"))));
}

#[test]
fn a_login_during_a_rename_is_the_one_that_stays() {
    let (_home, store) = store();
    let (a, b) = (server("a", "wss://example.com/acp"), server("b", "wss://example.com/acp"));
    for _ in 0..50 {
        store.save(None, &a).unwrap();
        store.log_in("a", ORIGIN, &secret("old")).unwrap();
        std::thread::scope(|s| {
            s.spawn(|| store.save(Some("a"), &b).unwrap());
            while store.log_in("b", ORIGIN, &secret("new")).is_err() {}
        });
        assert_eq!(store.token("b", ORIGIN).unwrap(), Token::Saved(Some(secret("new"))));
        store.remove("b").unwrap();
    }
}
