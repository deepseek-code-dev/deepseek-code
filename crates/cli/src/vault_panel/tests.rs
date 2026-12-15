use super::*;
use crate::args::{Cli, Commands};
use crossterm::event::KeyEvent;

fn key(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}

fn ctrl(c: char) -> Event {
    Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL))
}

#[test]
fn vault_commands_accept_only_metadata_and_hide_parse_errors() {
    for args in [
        "vault",
        "vault list",
        "vault audit",
        "vault add",
        "vault add cloud",
        "vault update cloud",
        "vault delete cloud",
    ] {
        let cli =
            Cli::try_parse_with_mode_source(std::iter::once("dcl").chain(args.split_whitespace()))
                .unwrap();
        assert!(matches!(cli.command, Some(Commands::Vault { .. })));
    }
    for args in [
        "vault add cloud private-value",
        "vault update cloud --secret=private-value",
        "vault --username private-value",
        "vault add private-value=oops",
        "vault delete",
        "vault update",
    ] {
        let error =
            Cli::try_parse_with_mode_source(std::iter::once("dcl").chain(args.split_whitespace()))
                .unwrap_err();
        assert!(!error.to_string().contains("private-value"));
    }
    let catalog: Vec<_> = crate::command_catalog::COMMANDS
        .iter()
        .map(|(name, description)| (name.to_string(), description.to_string()))
        .collect();
    let hits = crate::terminal::input::editor::matches(&catalog, "/vau");
    assert_eq!(catalog[hits[0]].0, "/vault");
    assert!(is_command(" /vault "));
    assert!(!is_command("/vaults"));
    assert!(!has_arguments(&"/vault ".chars().collect::<Vec<_>>()));
    assert!(has_arguments(
        &" \t/vault\nprivate-value".chars().collect::<Vec<_>>()
    ));
}

#[test]
fn password_username_and_secret_are_wholly_masked_even_after_paste() {
    assert_eq!(mask("x"), mask("longer-master-password"));
    let mut form = Form::new(None);
    assert_eq!(form.entry.policy, Policy::Auto);
    form.index = 7;
    form.change(Event::Paste("hidden-user\r\n".into()));
    assert_eq!(&*form.username, "hidden-user");
    form.change(key(KeyCode::Tab));
    assert!(!form.change(Event::Paste("hidden-value\n\t\x13".into())));
    assert_eq!(&*form.secret, "hidden-value");
    assert_eq!(form.index, 8);
    assert!(!form.rows().join("\n").contains("hidden"));
    assert_eq!(form.rows().join("\n").matches(mask("x")).count(), 2);
    form.change(ctrl('u'));
    form.entry.kind = Kind::SshKey;
    form.change(Event::Paste("private\r\nkey\n".into()));
    assert_eq!(&*form.secret, "private\nkey\n");
    assert!(form.change(ctrl('s')));
}

#[test]
fn escape_interrupt_and_pasted_confirmation_never_delete_or_save() {
    for event in [key(KeyCode::Esc), ctrl('c')] {
        assert!(cancelled(&event));
        assert!(!confirmed(&event));
        assert!(!Form::new(None).change(event));
    }
    assert!(!confirmed(&key(KeyCode::Enter)));
    assert!(!confirmed(&Event::Paste("y".into())));
    assert!(confirmed(&key(KeyCode::Char('y'))));
}

#[test]
fn edit_preserves_blank_fields_but_not_across_targets_and_never_displays_secrets() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let vault = Vault::open(dir.path())?;
    vault.initialize(Some("fixture-passphrase"))?;
    let mut form = Form::new(Some("cloud"));
    form.entry.kind = Kind::Basic;
    form.entry.target = "https://example.com/status".into();
    form.operations = "GET, POST".into();
    form.username.push_str("fixture-user");
    form.secret.push_str("fixture-secret");
    form.save(&vault).unwrap();
    assert!(form.save(&vault).is_err());
    let mut edit = Form::update(vault.list()?.remove(0));
    assert!(edit.username.is_empty() && edit.secret.is_empty());
    edit.index = 5;
    edit.change(key(KeyCode::Right));
    edit.save(&vault).unwrap();
    let saved = vault.list()?.remove(0);
    assert_eq!(saved.policy, Policy::Ask);
    assert_eq!(saved.operations, ["GET", "POST"]);
    edit.entry.target = "https://other.example.com/status".into();
    assert!(edit.save(&vault).is_err());
    let output = format!("{}\n{}", summary(&saved), vault.audit()?.join("\n"));
    assert!(!output.contains("fixture-"));
    vault.delete(&saved.name)?;
    assert!(vault.list()?.is_empty());
    Ok(())
}
