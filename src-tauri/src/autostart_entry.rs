//! The autostart entry Copywraith writes for the desktop, and how an entry
//! that already exists is brought up to date.
//!
//! Text handling only, so it is tested on every desktop; only Linux reads and
//! writes the file. The format is the Desktop Entry specification
//! (`autostart` section of the XDG Autostart specification).

/// The argument with which the autostart entry runs Copywraith: for the tray,
/// without the popup. A start without any command opens the popup instead,
/// because that is what the application menu, an AppImage and the Flatpak run.
pub(crate) const START_IN_BACKGROUND: &str = "--background";

/// The entry as Copywraith writes it when "Start at login" is turned on.
pub(crate) fn autostart_entry(launch_words: &[String], icon: &str) -> String {
    let mut words = launch_words.to_vec();
    // The popup is not wanted at login: the entry starts Copywraith for the tray.
    words.push(START_IN_BACKGROUND.to_string());
    let exec: Vec<String> = words.iter().map(|word| exec_quote(word)).collect();
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Copywraith\n\
         Comment=Local-first clipboard manager\n\
         Exec={}\n\
         Icon={icon}\n\
         Terminal=false\n\
         Categories=Utility;\n\
         X-GNOME-Autostart-enabled=true\n",
        exec.join(" ")
    )
}

/// The existing entry with its `Exec=` line brought up to date, or None when
/// nothing has to change. Every other line stays as it was written, so an
/// entry that was switched off in the desktop's settings stays switched off,
/// and a delay or any other line somebody added is kept.
///
/// The command gains the background argument when it lacks it. Its program is
/// replaced by this copy only when it is an absolute path that does not exist
/// any more, so the login start of a copy that was tried once does not move to
/// whatever runs next. Never inside a Flatpak: the paths of the desktop
/// cannot be seen from there.
pub(crate) fn repaired_entry(
    entry: &str,
    launch_words: &[String],
    inside_flatpak: bool,
) -> Option<String> {
    let mut updated = String::with_capacity(entry.len() + START_IN_BACKGROUND.len() + 1);
    let mut changed = false;
    for line in entry.split_inclusive('\n') {
        // `body` is the line without its end, so that the end is written back as it was.
        let body = line
            .strip_suffix('\n')
            .map(|rest| rest.strip_suffix('\r').unwrap_or(rest))
            .unwrap_or(line);
        let Some(command) = body.strip_prefix("Exec=") else {
            updated.push_str(line);
            continue;
        };
        match repaired_command(command, launch_words, inside_flatpak) {
            Some(command) => {
                updated.push_str("Exec=");
                updated.push_str(&command);
                changed = true;
            }
            None => updated.push_str(body),
        }
        updated.push_str(&line[body.len()..]);
    }
    changed.then_some(updated)
}

/// An `Exec=` command with the background argument, and with this copy's
/// program when the one it names is gone. None when it is already right.
fn repaired_command(
    command: &str,
    launch_words: &[String],
    inside_flatpak: bool,
) -> Option<String> {
    let words = exec_words(command);
    let program = words.first()?;

    let program_is_gone = !inside_flatpak
        && std::path::Path::new(program).is_absolute()
        && !std::path::Path::new(program).exists()
        && launch_words.first().is_none_or(|ours| ours != program);
    if program_is_gone {
        // The replacement is what "Start at login" would write now.
        return Some(exec_of(&autostart_entry(launch_words, "")));
    }
    if words.iter().any(|word| word == START_IN_BACKGROUND) {
        return None;
    }
    Some(format!("{} {START_IN_BACKGROUND}", command.trim_end()))
}

/// The command of an entry, without `Exec=`.
fn exec_of(entry: &str) -> String {
    entry
        .lines()
        .find_map(|line| line.strip_prefix("Exec="))
        .unwrap_or_default()
        .to_string()
}

/// Whether a start without a command has to be taken as the login start, so
/// that it must not open the popup: the entry is ours, the desktop still
/// starts it, and it was written before entries had the background argument.
pub(crate) fn opens_the_popup_at_login(entry: &str) -> bool {
    let lines: Vec<&str> = entry.lines().collect();
    if !lines.contains(&"Name=Copywraith") {
        return false;
    }
    // Switched off in the desktop's settings: the desktop does not run it.
    if lines
        .iter()
        .any(|line| matches!(*line, "Hidden=true" | "X-GNOME-Autostart-enabled=false"))
    {
        return false;
    }
    !lines
        .iter()
        .filter_map(|line| line.strip_prefix("Exec="))
        .any(|command| {
            exec_words(command)
                .iter()
                .any(|word| word == START_IN_BACKGROUND)
        })
}

/// The words of an `Exec=` command the way the desktop reads them. A desktop
/// entry escapes twice: every value of type string first undoes its own
/// backslashes (the general rule), and the `Exec` command is then split into
/// words with the quoting rule. Last, `%%` is a percent sign. A field code
/// (`%U`) is a word too.
fn exec_words(command: &str) -> Vec<String> {
    let unescaped = unescape_value(command);
    let mut words = split_arguments(&unescaped);
    for word in &mut words {
        *word = unescape_percent(word);
    }
    words
}

/// Undo the escaping of a value of type string: `\\` is a backslash, and
/// `\s`, `\n`, `\t`, `\r` are the characters they name. A backslash before
/// anything else stays, for the command's own quoting rule to read.
fn unescape_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut characters = value.chars();
    while let Some(character) = characters.next() {
        if character != '\\' {
            out.push(character);
            continue;
        }
        match characters.next() {
            Some('\\') => out.push('\\'),
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// `%%` is how a percent sign is written where `%` starts a field code.
fn unescape_percent(word: &str) -> String {
    word.replace("%%", "%")
}

/// Split a command whose values are unescaped into words by the quoting
/// rule: outside quotes a backslash escapes any character; inside double
/// quotes a backslash, a backtick, a dollar sign and the quote itself.
fn split_arguments(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut characters = command.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            // Outside quotes a backslash escapes any character.
            '\\' => {
                if let Some(escaped) = characters.next() {
                    word.push(escaped);
                }
                started = true;
            }
            // Inside quotes a backslash escapes a backslash, a backtick, a
            // dollar sign and the quote itself, as in a shell.
            '"' => {
                started = true;
                loop {
                    match characters.next() {
                        Some('"') | None => break,
                        Some('\\') => match characters.next() {
                            Some(escaped @ ('\\' | '`' | '$' | '"')) => word.push(escaped),
                            Some(other) => {
                                word.push('\\');
                                word.push(other);
                            }
                            None => word.push('\\'),
                        },
                        Some(other) => word.push(other),
                    }
                }
            }
            character if character.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            other => {
                word.push(other);
                started = true;
            }
        }
    }
    if started {
        words.push(word);
    }
    words
}

/// Quote one word of a desktop entry's `Exec` line. `%` starts a field code
/// there, and the file format takes one of two backslashes for itself.
pub(crate) fn exec_quote(word: &str) -> String {
    let word = word.replace('%', "%%");
    let plain = |c: char| c.is_ascii_alphanumeric() || "_-./:@+=,%".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        return word;
    }
    let mut quoted = String::from('"');
    for c in word.chars() {
        match c {
            '"' | '`' | '$' => quoted.push_str(r"\\"),
            '\\' => quoted.push_str(r"\\\"),
            _ => {}
        }
        quoted.push(c);
    }
    quoted.push('"');
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP_ID: &str = "ch.lkmc.copywraith";
    const OLD_ENTRY: &str = "[Desktop Entry]\nType=Application\nName=Copywraith\nComment=Local-first clipboard manager\nExec=/usr/bin/copywraith\nIcon=copywraith\nTerminal=false\nCategories=Utility;\nX-GNOME-Autostart-enabled=true\n";
    fn deb() -> Vec<String> {
        vec!["/usr/bin/copywraith".to_string()]
    }

    fn words(flatpak_id: Option<&str>, appimage: Option<&str>) -> Vec<String> {
        match (flatpak_id, appimage) {
            (Some(id), _) => vec!["flatpak".into(), "run".into(), id.to_string()],
            (None, Some(path)) => vec![path.to_string()],
            (None, None) => vec!["/tmp/.mount_COPYXY/usr/bin/copywraith".to_string()],
        }
    }

    #[test]
    fn the_entry_names_a_command_the_desktop_can_run() {
        let exec = |words: &[String]| exec_of(&autostart_entry(words, "copywraith"));
        assert_eq!(
            exec(&words(Some(APP_ID), None)),
            "flatpak run ch.lkmc.copywraith --background"
        );
        assert_eq!(exec(&deb()), "/usr/bin/copywraith --background");
        assert_eq!(
            exec(&words(None, Some("/home/me/My Apps/100% Copy.AppImage"))),
            "\"/home/me/My Apps/100%% Copy.AppImage\" --background"
        );
        assert_eq!(exec_quote(r#"/a "b" $c \d"#), r#""/a \\"b\\" \\$c \\\\d""#);
    }

    #[test]
    fn a_switched_off_entry_stays_switched_off_and_keeps_its_other_lines() {
        for switch in ["Hidden=true", "X-GNOME-Autostart-enabled=false"] {
            let old = OLD_ENTRY.replace(
                "X-GNOME-Autostart-enabled=true",
                &format!("X-GNOME-Autostart-Delay=12\n{switch}"),
            );
            let repaired = repaired_entry(&old, &deb(), false).unwrap();
            assert_eq!(
                exec_of(&repaired),
                "/usr/bin/copywraith --background",
                "{switch}"
            );
            for line in ["X-GNOME-Autostart-Delay=12", switch, "Icon=copywraith"] {
                assert!(
                    repaired.lines().any(|l| l == line),
                    "{switch}: {line} was lost"
                );
            }
            assert!(
                !repaired.contains("X-GNOME-Autostart-enabled=true"),
                "{switch}"
            );
            // A second run changes nothing.
            assert_eq!(repaired_entry(&repaired, &deb(), false), None, "{switch}");
            // And such an entry is not mistaken for the login start.
            assert!(!opens_the_popup_at_login(&old), "{switch}");
            assert!(!opens_the_popup_at_login(&repaired), "{switch}");
        }
    }

    #[test]
    fn an_entry_of_another_copy_that_still_exists_keeps_its_program() {
        let dir = tempfile::tempdir().unwrap();
        let other = dir.path().join("Copywraith.AppImage");
        std::fs::write(&other, "#!/bin/sh\n").unwrap();
        let old = format!(
            "[Desktop Entry]\nName=Copywraith\nExec=\"{}\"\n",
            other.display()
        );

        let repaired = repaired_entry(&old, &deb(), false).unwrap();
        assert_eq!(
            exec_of(&repaired),
            format!("\"{}\" --background", other.display())
        );
        assert_eq!(repaired.lines().count(), 3, "only the Exec line changes");
        assert!(repaired.starts_with("[Desktop Entry]\nName=Copywraith\nExec="));
        // A debug build tried once: same rule, relative or absolute.
        let debug = "[Desktop Entry]\nName=Copywraith\nExec=target/debug/copywraith\n";
        assert_eq!(
            exec_of(repaired_entry(debug, &deb(), false).unwrap().trim()),
            "target/debug/copywraith --background"
        );
        // A plain name is kept as well.
        assert_eq!(
            exec_of(
                repaired_entry("Exec=copywraith\n", &deb(), false)
                    .unwrap()
                    .trim()
            ),
            "copywraith --background"
        );
    }

    #[test]
    fn a_program_that_is_gone_is_replaced() {
        let old = "[Desktop Entry]\nName=Copywraith\nExec=/home/me/Downloads/Copywraith.AppImage --background\n";
        let repaired = repaired_entry(
            old,
            &words(None, Some("/home/me/Apps/Copywraith.AppImage")),
            false,
        )
        .unwrap();
        assert_eq!(
            exec_of(&repaired),
            "/home/me/Apps/Copywraith.AppImage --background"
        );
        assert!(!repaired.contains("Downloads"));
    }

    #[test]
    fn a_flatpak_command_only_gains_the_argument() {
        let old = format!("[Desktop Entry]\nName=Copywraith\nExec=flatpak run {APP_ID}\n");
        let repaired = repaired_entry(&old, &deb(), false).unwrap();
        assert_eq!(
            exec_of(&repaired),
            "flatpak run ch.lkmc.copywraith --background"
        );
        assert_eq!(repaired_entry(&repaired, &deb(), false), None);
    }

    #[test]
    fn inside_a_flatpak_the_program_is_never_replaced() {
        // The desktop's paths cannot be seen from the sandbox.
        let old = "[Desktop Entry]\nName=Copywraith\nExec=/usr/bin/copywraith\n";
        let repaired = repaired_entry(old, &words(Some(APP_ID), None), true).unwrap();
        assert_eq!(exec_of(&repaired), "/usr/bin/copywraith --background");
        let gone = "[Desktop Entry]\nName=Copywraith\nExec=/gone/anywhere/copywraith\n";
        assert_eq!(
            exec_of(repaired_entry(gone, &deb(), true).unwrap().trim()),
            "/gone/anywhere/copywraith --background"
        );
    }

    #[test]
    fn the_entry_of_an_older_version_is_told_from_the_login_start() {
        assert!(opens_the_popup_at_login(OLD_ENTRY));
        assert!(!opens_the_popup_at_login(&autostart_entry(
            &deb(),
            "copywraith"
        )));
        // Somebody else's entry is not mistaken for ours.
        assert!(!opens_the_popup_at_login(
            "[Desktop Entry]\nName=Other\nExec=copywraith\n"
        ));
        // Quoting and escapes are read the way the desktop reads them.
        assert!(opens_the_popup_at_login(
            "[Desktop Entry]\nName=Copywraith\nExec=\"/usr/bin/copywraith\"\n"
        ));
        assert!(!opens_the_popup_at_login(
            "[Desktop Entry]\nName=Copywraith\nExec=\"/usr/bin/copywraith\" --background \n"
        ));
        // An argument that merely contains the word is not the word.
        assert!(opens_the_popup_at_login(
            "[Desktop Entry]\nName=Copywraith\nExec=copywraith --background-music\n"
        ));
    }

    #[test]
    fn line_ends_and_an_entry_without_a_command_are_left_alone() {
        let windows = "[Desktop Entry]\r\nName=Copywraith\r\nExec=copywraith\r\n";
        let repaired = repaired_entry(windows, &deb(), false).unwrap();
        assert_eq!(
            repaired,
            "[Desktop Entry]\r\nName=Copywraith\r\nExec=copywraith --background\r\n"
        );

        // No final newline: none is added.
        let last = "[Desktop Entry]\nExec=copywraith";
        assert_eq!(
            repaired_entry(last, &deb(), false).unwrap(),
            "[Desktop Entry]\nExec=copywraith --background"
        );

        // Without an Exec line, or with an empty one, there is nothing to repair.
        assert_eq!(
            repaired_entry("[Desktop Entry]\nName=Copywraith\n", &deb(), false),
            None
        );
        assert_eq!(repaired_entry("Exec=\n", &deb(), false), None);
        assert_eq!(repaired_entry("", &deb(), false), None);
    }

    #[test]
    fn the_words_of_a_command_are_read_as_the_desktop_reads_them() {
        assert_eq!(
            exec_words("flatpak run ch.lkmc.copywraith"),
            ["flatpak", "run", "ch.lkmc.copywraith"]
        );
        assert_eq!(
            exec_words("\"/home/me/My Apps/Copywraith.AppImage\" --background"),
            ["/home/me/My Apps/Copywraith.AppImage", "--background"]
        );
        assert_eq!(
            exec_words("copy\\ writ --toggle"),
            ["copy writ", "--toggle"]
        );
        assert_eq!(
            exec_words("copywraith  --background"),
            ["copywraith", "--background"]
        );
        // In the file: inside quotes a backslash escapes a backslash, a backtick,
        // a dollar sign and the quote itself; outside it escapes anything.
        assert_eq!(
            exec_words(r#""a \"b\" c" "$d" "e\\\\" unquoted\ escape"#),
            ["a \"b\" c", "$d", "e\\", "unquoted escape"]
        );
        // The value's own escaping comes first: `\\` is one backslash.
        assert_eq!(exec_words(r#""a\\b" copy\\ writ"#), [r"a\b", "copy writ"]);
        // `\s` is a space in the value, and so ends the word there.
        assert_eq!(exec_words("copy\\s writ"), ["copy", "writ"]);
        assert_eq!(
            exec_words("\"100%% Copy.AppImage\""),
            ["100% Copy.AppImage"]
        );
        assert_eq!(exec_words("copywraith %U"), ["copywraith", "%U"]);
        assert_eq!(exec_words("  "), Vec::<String>::new());
        assert_eq!(exec_words("\"unterminated"), ["unterminated"]);
    }

    /// File names that exercise both levels of escaping. Windows does not
    /// allow a quote, a backtick or a backslash in one.
    fn tricky_names() -> Vec<String> {
        let names = vec![
            "plain.AppImage".to_string(),
            "My Apps.AppImage".to_string(),
            "100% Copy.AppImage".to_string(),
            "a$b.AppImage".to_string(),
        ];
        #[cfg(not(windows))]
        let names = {
            let mut names = names;
            names.extend([
                r#"a"b.AppImage"#.to_string(),
                "a`b.AppImage".to_string(),
                r"a\b.AppImage".to_string(),
            ]);
            names
        };
        names
    }

    #[test]
    fn what_the_entry_writes_reads_back_and_is_never_taken_for_a_gone_program() {
        let dir = tempfile::tempdir().unwrap();
        for name in tricky_names() {
            let file = dir.path().join(&name);
            std::fs::write(&file, "#!/bin/sh\n").unwrap();
            let path = file.to_string_lossy().into_owned();
            let mine = vec![path.clone()];

            let written = autostart_entry(&mine, "copywraith");
            assert_eq!(
                exec_words(&exec_of(&written)),
                [path.as_str(), "--background"],
                "{name}: what the entry writes reads back"
            );

            // What a version without the argument wrote for the same program.
            let old = written.replace(" --background", "");
            assert!(
                old.ends_with('\n') && !old.contains("--background"),
                "{name}"
            );
            let without_argument = exec_of(&old);

            let same = repaired_entry(&old, &mine, false).unwrap();
            assert_eq!(
                exec_of(&same),
                exec_of(&written),
                "{name}: the same copy only gains the argument"
            );
            assert_eq!(
                repaired_entry(&same, &mine, false),
                None,
                "{name}: a second run changes nothing"
            );

            let other = repaired_entry(&old, &deb(), false).unwrap();
            assert_eq!(
                exec_of(&other),
                format!("{without_argument} --background"),
                "{name}: another copy keeps the program and gains the argument"
            );
        }
    }
}
