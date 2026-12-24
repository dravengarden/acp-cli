//! Saved servers: what the user wrote stays, and nothing is lost when several processes change it.

use acp_cli_core::servers::{Server, Store, Target};

fn store() -> (tempfile::TempDir, Store) {
    let home = tempfile::tempdir().unwrap();
    let store = Store::new(home.path().join("config"), home.path().join("state"));
    (home, store)
}
fn server(name: &str) -> Server {
    Server { name: name.into(), target: Target::Command(vec![name.into(), "--acp".into()]) }
}
fn names(store: &Store) -> Vec<String> {
    store.load().unwrap().servers.into_iter().map(|(s, _)| s.name).collect()
}

#[test]
fn a_server_is_saved_changed_and_removed() {
    let (_home, store) = store();
    assert!(names(&store).is_empty());
    store.save(None, &server("codex")).unwrap();
    store.save(None, &server("claude")).unwrap();
    store.set_default(Some("codex")).unwrap();
    store.note("codex", |n| n.used = Some(5)).unwrap();
    assert_eq!(names(&store), ["codex", "claude"], "the last used is first");

    store.save(Some("codex"), &server("mine")).unwrap();
    let catalog = store.load().unwrap();
    assert_eq!(catalog.default.as_deref(), Some("mine"));
    assert_eq!(catalog.servers[0].1.used, Some(5), "the notes move along");
    assert_eq!(catalog.get("mine").unwrap().target, server("mine").target);

    store.remove("mine").unwrap();
    assert_eq!(names(&store), ["claude"]);
    assert_eq!(store.load().unwrap().default, None);
}

#[test]
fn the_interface_can_be_configured() {
    let (home, store) = store();
    assert!(!store.interface().unwrap().vim);
    std::fs::create_dir_all(home.path().join("config")).unwrap();
    let write = |text: &str| std::fs::write(store.config_file(), text).unwrap();
    write(
        "[interface]\nvim = true\nsave_prompts = false\n[interface.keys]\nhelp = \"f2\"\nstash = []\nview = [\"f3\", \"f4\"]",
    );
    let interface = store.interface().unwrap();
    assert!(interface.vim && interface.forget_prompts);
    assert_eq!(interface.keys["help"], ["f2"]);
    assert_eq!((interface.keys["stash"].len(), interface.keys["view"].len()), (0, 2));
    for wrong in ["interface = 1", "[interface]\nvim = 1", "[interface]\nvi = true", "[interface.keys]\nhelp = 3"] {
        write(wrong);
        assert!(store.interface().unwrap_err().to_string().contains("config.toml"), "{wrong}");
    }
}

#[test]
fn names_are_checked() {
    let (_home, store) = store();
    store.save(None, &server("codex")).unwrap();
    for name in ["", "-x", "a b", "servers", "codex"] {
        assert!(store.save(None, &server(name)).is_err(), "{name:?}");
    }
    assert!(store.save(Some("gone"), &server("new")).is_err());
    assert_eq!(names(&store), ["codex"]);
}

#[test]
fn what_the_user_wrote_stays() {
    let (home, store) = store();
    let text = "# mine\ndefault_server = \"a\"\n\n# work\n[servers.a]\ncommand = [\"a\"] # fast\nnote = 1\n";
    std::fs::create_dir_all(home.path().join("config")).unwrap();
    std::fs::write(store.config_file(), text).unwrap();
    store.save(None, &server("b")).unwrap();
    let now = std::fs::read_to_string(store.config_file()).unwrap();
    assert!(now.starts_with(text), "{now}");
    store.save(Some("a"), &server("a")).unwrap();
    let now = std::fs::read_to_string(store.config_file()).unwrap();
    assert!(now.contains("# mine") && now.contains("# work") && now.contains("note = 1"), "{now}");
}

#[test]
fn a_broken_file_is_reported_and_left_alone() {
    let (home, store) = store();
    std::fs::create_dir_all(home.path().join("config")).unwrap();
    for text in ["[servers", "[servers.a]\ncommand = \"a\"\n", "[servers.a]\ncommand = [\"a\"]\nurl = \"wss://a\"\n"] {
        std::fs::write(store.config_file(), text).unwrap();
        let error = store.load().unwrap_err().to_string();
        assert!(error.contains("config.toml"), "{error}");
    }
    std::fs::write(store.config_file(), "[servers").unwrap();
    assert!(store.save(None, &server("b")).is_err());
    assert_eq!(std::fs::read_to_string(store.config_file()).unwrap(), "[servers");
}

#[cfg(unix)]
#[test]
fn a_link_stays_a_link() {
    let (home, store) = store();
    let real = home.path().join("dotfiles.toml");
    std::fs::write(&real, "").unwrap();
    std::fs::create_dir_all(home.path().join("config")).unwrap();
    std::os::unix::fs::symlink(&real, store.config_file()).unwrap();
    store.save(None, &server("a")).unwrap();
    assert!(store.config_file().is_symlink());
    assert!(std::fs::read_to_string(real).unwrap().contains("servers.a"));
}

#[test]
fn a_command_is_read_as_it_is_written() {
    let words = ["npx", "-y", "@scope/agent@2", "a b", "it's", "", "\"q\"", "\\"].map(String::from).to_vec();
    let target = Target::Command(words);
    assert_eq!(Target::parse(&target.to_string()).unwrap(), target);
    assert_eq!(Target::parse(" wss://host/acp ").unwrap(), Target::Url("wss://host/acp".into()));
    assert!(Target::parse("a 'b").is_err() && Target::parse("  ").is_err());
}
