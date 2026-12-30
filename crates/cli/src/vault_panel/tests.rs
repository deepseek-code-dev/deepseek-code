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
fn only_credential_changes_trigger_management_verification() {
    for has_entry in [false, true] {
        let action = |key| Change::from_key(key, has_entry);
        assert_eq!(action(KeyCode::Char('a')), Some(Change::Add));
        assert_eq!(action(KeyCode::Char('A')), Some(Change::Add));
        assert_eq!(
            action(KeyCode::Char('E')),
            has_entry.then_some(Change::Edit)
        );
        assert_eq!(
            action(KeyCode::Char('d')),
            has_entry.then_some(Change::Delete)
        );
        assert_eq!(
            action(KeyCode::Enter),
            Some(if has_entry { Change::Edit } else { Change::Add })
        );
        for key in ['c', 'H', 'l', 'T'] {
            assert_eq!(action(KeyCode::Char(key)), None);
        }
    }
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
        "vault get cloud",
        "vault exists cloud private-value=oops",
        "vault add cloud --json",
        "vault run",
        "vault run private-value",
        "vault run --env-file refs --",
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
    assert!(is_command(" /otp "));
    assert!(!is_command("/otps"));
    assert!(has_arguments(&"/otp 123456".chars().collect::<Vec<_>>()));
    assert!(!has_arguments(&"/otp ".chars().collect::<Vec<_>>()));
    assert!(!has_arguments(&"/vault ".chars().collect::<Vec<_>>()));
    assert!(has_arguments(
        &" \t/vault\nprivate-value".chars().collect::<Vec<_>>()
    ));
}

#[test]
fn queries_forward_names_and_json_and_run_preserves_child_options() {
    let parse = |args: &str| {
        let cli = Cli::try_parse_with_mode_source(
            ["dcl", "vault"].into_iter().chain(args.split_whitespace()),
        )
        .unwrap();
        match cli.command {
            Some(Commands::Vault {
                action: Some(command),
            }) => command,
            _ => panic!("expected a vault command"),
        }
    };
    for query in [
        "list",
        "list cloud",
        "get cloud password",
        "exists cloud",
        "exists cloud api.key",
        "audit",
        "audit cloud",
        "status",
    ] {
        for suffix in ["", " --json"] {
            let args = format!("{query}{suffix}");
            assert_eq!(parse(&args).query().unwrap().join(" "), args);
        }
    }
    let Command::Run { env_file, command } =
        parse("run --env-file refs -- tool --rc -C x --json --help")
    else {
        panic!("expected run");
    };
    assert_eq!(env_file, Some(PathBuf::from("refs")));
    assert_eq!(command, ["tool", "--rc", "-C", "x", "--json", "--help"]);
    assert!(matches!(
        parse("run -- tool"),
        Command::Run { env_file: None, .. }
    ));
}

#[test]
fn password_cursor_tracks_masked_characters_and_clearing() {
    let mut value = String::new();
    let check = |text: &str, count: usize| {
        let row = masked_input("Master password:  ", text, true);
        let rows = [row, masked_input("Confirm password: ", "", false)];
        let (lines, y, x) = render(
            "New master password",
            &rows,
            (0, rows[0].width()),
            &["Enter next"],
            (80, 24),
        );
        assert_eq!((y, x), (2, 20 + count));
        assert_eq!(
            lines[y].0,
            format!("› Master password:  {}", "•".repeat(count))
        );
        assert!(lines[3].0.contains("Confirm password"));
        assert!(lines[1].0.is_empty() && lines[4].0.is_empty());
    };
    check(&value, 0);
    input(&mut value, key(KeyCode::Char('a')), false);
    check(&value, 1);
    input(&mut value, Event::Paste("测🦀\n".into()), false);
    check(&value, 3);
    assert_eq!(masked_input("", &value, false), "••••••••");
    input(&mut value, key(KeyCode::Backspace), false);
    check(&value, 2);
    input(&mut value, ctrl('u'), false);
    check(&value, 0);
}

#[test]
fn arrow_keys_reach_add_and_save_without_stopping_on_gaps() {
    let mut form = Form::new(None);
    for _ in 0..6 {
        form.change(key(KeyCode::Down));
    }
    let (rows, (row, _)) = form.rows();
    assert!(rows[row].contains("+ Add field"));
    assert!(!form.change(Event::Paste("not a field".into())));
    form.change(ctrl('d'));
    assert!(!form.change(key(KeyCode::Enter)));
    assert_eq!(form.fields.len(), 2);
    let (rows, (row, column)) = form.rows();
    assert!(rows[row - 1].is_empty());
    assert_eq!(rows[row].trim(), "Field 2");
    assert_eq!(column, 13);
    form.change(key(KeyCode::Up));
    assert_eq!(form.index, FIRST_FIELD + 1);
    for _ in 0..4 {
        form.change(key(KeyCode::Tab));
    }
    let (rows, focus) = form.rows();
    assert!(rows[focus.0].starts_with("Save"));
    assert!(form.change(key(KeyCode::Enter)));
    let (lines, y, x) = render(
        "Add credential",
        &rows,
        focus,
        &["Enter save · Esc cancel"],
        (24, 8),
    );
    assert!(lines.len() <= 8 && lines.iter().all(|(text, _)| text.width() < 24));
    assert!(lines[y].0.starts_with("› Save"));
    assert!(x < 24);
}

#[test]
fn all_values_are_masked_even_after_paste() {
    let mut form = Form::new(None);
    assert!(form.entry.enabled);
    form.change(key(KeyCode::Tab));
    form.change(Event::Paste("中a".into()));
    assert_eq!(form.rows().1, (1, 16));
    for _ in 0..3 {
        form.change(key(KeyCode::Tab));
    }
    form.change(Event::Paste("username".into()));
    form.change(key(KeyCode::Tab));
    form.change(Event::Paste("hidden-user".into()));
    assert_eq!(&*form.fields[0].value, "hidden-user");
    form.change(ctrl('a'));
    form.change(Event::Paste("custom.key".into()));
    form.change(key(KeyCode::Tab));
    assert!(!form.change(Event::Paste("hidden-value\n\t\x13".into())));
    assert_eq!(&*form.fields[1].value, "hidden-value\n\t");
    assert_eq!(form.index, 7);
    let (rows, (row, column)) = form.rows();
    assert!(!rows.join("\n").contains("hidden"));
    assert_eq!(rows[6], "  Value      ••••••••");
    assert_eq!(rows[row], format!("  Value      {}", "•".repeat(14)));
    assert_eq!(column, 27);
    form.change(ctrl('u'));
    assert_eq!(form.rows().1, (row, 13));
    form.change(Event::Paste("private\r\nkey\n".into()));
    assert_eq!(&*form.fields[1].value, "private\nkey\n");
    assert!(form.change(ctrl('s')));
    form.change(ctrl('d'));
    assert_eq!(form.fields.len(), 1);
    assert_eq!(form.fields[0].name, "username");
    form.change(ctrl('d'));
    assert_eq!(form.index, FIRST_FIELD);
    assert!(form.fields[0].name.is_empty());
}

#[test]
fn platform_templates_focus_the_first_masked_value_and_skip_empty_fields() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let vault = Vault::open(dir.path())?;
    vault.initialize(Some("fixture-passphrase"))?;
    for (platform, names) in PLATFORMS {
        let name = platform.to_ascii_lowercase();
        let mut form = Form::new(Some(&name));
        for required in ["username", "password", "apikey"] {
            assert!(names.contains(&required), "{platform}: {required}");
        }
        assert!(form.save(&vault).is_err());
        assert_eq!(form.index, FIRST_FIELD);
        for field in *names {
            let (rows, (row, _)) = form.rows();
            assert_eq!(rows[row].trim(), *field);
            form.change(key(KeyCode::Tab));
        }
        assert_eq!(form.index, form.add_index());
        form.change(key(KeyCode::Up));
        form.change(Event::Paste("fixture-value".into()));
        let (rows, (row, col)) = form.rows();
        assert!(!rows.join("\n").contains("fixture-value"));
        assert_eq!(col, 13 + "fixture-value".len());
        assert!(rows[row].ends_with(&"•".repeat("fixture-value".len())));
        form.save(&vault).unwrap();
        let saved = vault.list()?.remove(0);
        assert_eq!(saved.name, name);
        assert_eq!(saved.fields, [*names.last().unwrap()]);
        let edit = Form::update(saved);
        assert!(edit.presets.is_empty());
        assert_eq!(edit.fields.len(), 1);
        vault.delete(&name)?;
    }
    Ok(())
}

#[test]
fn platform_and_custom_fields_can_be_combined_without_overwriting_entries() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let vault = Vault::open(dir.path())?;
    vault.initialize(Some("fixture-passphrase"))?;
    let mut form = Form::new(Some("Cloudflare"));
    assert_eq!(form.presets[0].name, "token");
    form.change(Event::Paste("fixture-token".into()));
    form.change(key(KeyCode::Down));
    form.change(Event::Paste("fixture-key".into()));
    form.change(ctrl('u'));
    form.change(key(KeyCode::Down));
    form.change(Event::Paste("fixture-account".into()));
    form.change(ctrl('a'));
    form.change(Event::Paste("token".into()));
    assert_eq!(form.save(&vault), Err("Use distinct field names."));
    form.change(ctrl('u'));
    form.change(Event::Paste("zone_id".into()));
    form.change(key(KeyCode::Enter));
    form.change(Event::Paste("fixture-zone".into()));
    form.save(&vault).unwrap();
    let mut other = Form::new(Some("Cloudflare"));
    other.change(ctrl('d'));
    assert_eq!(other.presets[0].name, "apikey");
    other.change(Event::Paste("fixture-other".into()));
    assert!(other.save(&vault).is_err());
    assert_eq!(other.index, 0);
    other.change(Event::Paste("-work".into()));
    other.save(&vault).unwrap();
    let entries = vault.list()?;
    assert_eq!(entries[0].name, "Cloudflare");
    assert_eq!(entries[0].fields, ["token", "account_id", "zone_id"]);
    assert_eq!(entries[1].name, "Cloudflare-work");
    assert_eq!(entries[1].fields, ["apikey"]);
    Ok(())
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
fn edit_can_correct_a_credential_name_without_retyping_values() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let vault = Vault::open(dir.path())?;
    vault.initialize(Some("fixture-passphrase"))?;
    let mut entry = Entry {
        name: "cloudfalre".into(),
        fields: vec!["username".into(), "password".into()],
        ..Entry::default()
    };
    let values = Fields::from([
        ("username".into(), Zeroizing::new("fixture-user".into())),
        ("password".into(), Zeroizing::new("fixture-secret".into())),
    ]);
    vault.save(&entry, &values)?;
    let mut edit = Form::update(entry.clone());
    assert_eq!(edit.index, 0);
    edit.change(key(KeyCode::Tab));
    edit.change(key(KeyCode::Up));
    edit.change(ctrl('u'));
    assert!(edit.save(&vault).is_err());
    edit.change(Event::Paste("cloudflare".into()));
    assert_eq!(edit.rows().0[0], "Name         cloudflare");
    assert!(edit.fields.iter().all(|field| field.value.is_empty()));
    assert!(edit.change(ctrl('s')));
    edit.save(&vault).unwrap();
    entry.name = "cloudflare".into();
    assert_eq!(vault.list()?, [entry]);
    Ok(())
}

#[test]
fn edit_preserves_blank_values_by_name_and_only_saves_remaining_fields() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let vault = Vault::open(dir.path())?;
    vault.initialize(Some("fixture-passphrase"))?;
    let mut form = Form::new(Some("cloud"));
    form.change(Event::Paste("Cloud account".into()));
    form.change(key(KeyCode::Tab));
    form.change(key(KeyCode::Left));
    form.change(key(KeyCode::Tab));
    form.change(Event::Paste("4102444800".into()));
    form.change(key(KeyCode::Tab));
    form.change(Event::Paste("username".into()));
    form.change(key(KeyCode::Tab));
    form.change(Event::Paste("fixture-user".into()));
    form.change(ctrl('a'));
    form.change(Event::Paste("username".into()));
    form.change(key(KeyCode::Down));
    assert_eq!(form.save(&vault), Err("Use distinct field names."));
    assert_eq!(form.index, FIRST_FIELD + 2);
    form.change(ctrl('u'));
    form.change(Event::Paste("password".into()));
    form.change(key(KeyCode::Tab));
    assert!(form.save(&vault).is_err());
    form.change(Event::Paste("fixture-secret".into()));
    form.save(&vault).unwrap();
    assert!(form.save(&vault).is_err());
    let mut edit = Form::update(vault.list()?.remove(0));
    assert!(summary(&edit.entry).contains("disabled"));
    assert!(edit.fields.iter().all(|field| field.value.is_empty()));
    assert_eq!(edit.rows().0.join("\n").matches("••••••••").count(), 2);
    edit.index = FIRST_FIELD + 1;
    assert_eq!(edit.rows().1, (6, 13));
    edit.index = 1;
    edit.change(key(KeyCode::Tab));
    edit.change(key(KeyCode::Right));
    edit.index = FIRST_FIELD + 2;
    edit.change(ctrl('u'));
    edit.change(Event::Paste("apikey".into()));
    assert!(edit.save(&vault).is_err());
    edit.change(ctrl('d'));
    edit.change(ctrl('a'));
    edit.change(Event::Paste("token".into()));
    edit.change(key(KeyCode::Tab));
    edit.change(Event::Paste("fixture-token".into()));
    edit.save(&vault).unwrap();
    let saved = vault.list()?.remove(0);
    assert!(saved.enabled);
    assert_eq!(saved.description, "Cloud account");
    assert_eq!(saved.expires_at, Some(4102444800));
    assert_eq!(saved.fields, ["username", "token"]);
    let output = format!("{}\n{}", summary(&saved), vault.audit()?.join("\n"));
    assert!(!output.contains("fixture-"));
    vault.delete(&saved.name)?;
    assert!(vault.list()?.is_empty());
    Ok(())
}

#[test]
fn copying_a_field_respects_disabled_credentials_and_reports_no_value() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let vault = Vault::open(dir.path())?;
    vault.initialize(Some("mock passphrase"))?;
    vault.insert_field("zip", "password", Zeroizing::new("fixture-secret".into()))?;
    let mut copied = String::new();
    copy_field(&vault, "zip", "password", |text| {
        copied = text.into();
        Ok(())
    })
    .unwrap();
    assert_eq!(copied, "fixture-secret");
    let failed = copy_field(&vault, "zip", "password", |text| anyhow::bail!("{text}")).unwrap_err();
    assert!(failed.contains("No clipboard") && !failed.contains("fixture"));
    let mut entry = vault.list()?.remove(0);
    entry.enabled = false;
    vault.save(&entry, &Fields::new())?;
    assert!(copy_field(&vault, "zip", "password", |_| unreachable!()).is_err());
    Ok(())
}
