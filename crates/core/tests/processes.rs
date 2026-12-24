//! Several processes change the saved servers at once. The test starts itself again to get them.

use std::process::Command;

use acp_cli_core::servers::{Server, Store, Target};

const HOME: &str = "ACP_CLI_TEST_HOME";
const WHO: &str = "ACP_CLI_TEST_WHO";
const PROCESSES: usize = 4;
const CHANGES: usize = 25;

fn store(home: &std::path::Path) -> Store {
    Store::new(home.join("config"), home.join("state"))
}

/// Does nothing unless the other test started it.
#[test]
fn one_process() {
    let (Some(home), Ok(who)) = (std::env::var_os(HOME), std::env::var(WHO)) else { return };
    let store = store(home.as_ref());
    for n in 0..CHANGES {
        let server = |name: String| Server { name, target: Target::Command(vec!["agent".into()]) };
        store.save(None, &server(format!("{who}-{n}"))).unwrap();
        store.save(None, &server(format!("{who}-{n}-gone"))).unwrap();
        store.remove(&format!("{who}-{n}-gone")).unwrap();
        store.note("shared", |notes| notes.used = Some(notes.used.unwrap_or(0) + 1)).unwrap();
    }
}

#[test]
fn no_change_is_lost() {
    let home = tempfile::tempdir().unwrap();
    let start = |who: usize| {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", "one_process"]).env(HOME, home.path()).env(WHO, format!("p{who}"));
        command.spawn().unwrap()
    };
    let children: Vec<_> = (0..PROCESSES).map(start).collect();
    for mut child in children {
        assert!(child.wait().unwrap().success());
    }
    let store = store(home.path());
    store.save(None, &Server { name: "shared".into(), target: Target::Command(vec!["agent".into()]) }).unwrap();
    let catalog = store.load().unwrap();
    assert_eq!(catalog.servers.len(), PROCESSES * CHANGES + 1);
    let shared = catalog.servers.iter().find(|(s, _)| s.name == "shared").unwrap();
    assert_eq!(shared.1.used, Some((PROCESSES * CHANGES) as u64));
}
