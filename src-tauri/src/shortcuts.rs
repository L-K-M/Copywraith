//! Global shortcuts that Copywraith registers itself: what Settings asks for,
//! and what the system took.
//!
//! Desktops that own their shortcuts (GNOME on Wayland, KDE) are served by
//! `linux::shortcuts` instead and never reach this module.

use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};

use crate::models::{
    KeptShortcut, Settings, ShortcutAction, ShortcutBinding, ShortcutProblem, UpdateSettingsResult,
};
use crate::storage::LocalStorage;

/// The actions, in the order Settings lists them.
pub(crate) const ACTIONS: [ShortcutAction; 3] = [
    ShortcutAction::TogglePopup,
    ShortcutAction::StarredPopup,
    ShortcutAction::PastePlaintext,
];

/// What became of the accelerator Settings holds for one action.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Intention {
    /// The field is empty: the action has no shortcut.
    Off,
    /// Hand this shortcut to the system.
    Register(Shortcut),
    /// Leave it alone, for this reason.
    Skip(ShortcutProblem),
}

/// One action and the text Settings holds for it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Planned {
    action: ShortcutAction,
    /// The stored accelerator, trimmed.
    accelerator: String,
    intention: Intention,
}

/// What the system did with an accelerator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Registered,
    Off,
    Skip(ShortcutProblem),
    Refused,
}

/// Keys that Copywraith may take on their own: they do not type, move or edit,
/// so no application loses them. Every other key needs a modifier.
fn works_alone(key: Code) -> bool {
    matches!(
        key,
        Code::F1
            | Code::F2
            | Code::F3
            | Code::F4
            | Code::F5
            | Code::F6
            | Code::F7
            | Code::F8
            | Code::F9
            | Code::F10
            | Code::F11
            | Code::F12
            | Code::F13
            | Code::F14
            | Code::F15
            | Code::F16
            | Code::F17
            | Code::F18
            | Code::F19
            | Code::F20
            | Code::F21
            | Code::F22
            | Code::F23
            | Code::F24
            | Code::Insert
            | Code::PrintScreen
            | Code::ScrollLock
    )
}

/// A shortcut without Command, Control, Option or Super takes its key away
/// from every application, unless the key is one that may be taken on its own.
fn may_be_registered(shortcut: &Shortcut) -> bool {
    shortcut
        .mods
        .intersects(Modifiers::ALT | Modifiers::CONTROL | Modifiers::META | Modifiers::SUPER)
        || works_alone(shortcut.key)
}

/// Read the three accelerators and decide which ones may be registered, before
/// any of them reaches the system. A later action gives way to an earlier one
/// that names the same keys.
fn plan(settings: &Settings) -> Vec<Planned> {
    let mut plan: Vec<Planned> = ACTIONS
        .iter()
        .map(|action| {
            let accelerator = settings.shortcut(*action).trim();
            let intention = if accelerator.is_empty() {
                Intention::Off
            } else {
                match accelerator.parse::<Shortcut>() {
                    Ok(shortcut) if may_be_registered(&shortcut) => Intention::Register(shortcut),
                    Ok(_) => Intention::Skip(ShortcutProblem::BareKey),
                    Err(_) => Intention::Skip(ShortcutProblem::Invalid),
                }
            };
            Planned {
                action: *action,
                accelerator: accelerator.to_string(),
                intention,
            }
        })
        .collect();

    for later in 1..plan.len() {
        let Intention::Register(shortcut) = plan[later].intention else {
            continue;
        };
        let earlier = plan[..later]
            .iter()
            .find(|planned| planned.intention == Intention::Register(shortcut));
        if let Some(earlier) = earlier {
            plan[later].intention = Intention::Skip(ShortcutProblem::DuplicateOf(earlier.action));
        }
    }

    plan
}

/// Hand the planned shortcuts to the system, one by one. An accelerator the
/// system refuses is reported and leaves the others alone.
fn apply(
    plan: &[Planned],
    mut register: impl FnMut(ShortcutAction, Shortcut) -> Result<(), String>,
) -> Vec<Outcome> {
    plan.iter()
        .map(|planned| match planned.intention {
            Intention::Off => Outcome::Off,
            Intention::Skip(problem) => Outcome::Skip(problem),
            Intention::Register(shortcut) => match register(planned.action, shortcut) {
                Ok(()) => Outcome::Registered,
                Err(_) => Outcome::Refused,
            },
        })
        .collect()
}

fn bindings(plan: &[Planned], outcomes: &[Outcome]) -> Vec<ShortcutBinding> {
    plan.iter()
        .zip(outcomes)
        .map(|(planned, outcome)| ShortcutBinding {
            action: planned.action,
            accelerator: planned.accelerator.clone(),
            problem: match outcome {
                Outcome::Registered | Outcome::Off => None,
                Outcome::Skip(problem) => Some(*problem),
                Outcome::Refused => Some(ShortcutProblem::Refused),
            },
        })
        .collect()
}

/// Register what Settings asks for. The caller unregisters the shortcuts of
/// the previous round first.
pub(crate) fn register(app: &tauri::AppHandle, settings: &Settings) -> Vec<ShortcutBinding> {
    let plan = plan(settings);
    let outcomes = apply(&plan, |action, shortcut| {
        let handler_app = app.clone();
        app.global_shortcut()
            .on_shortcut(shortcut, move |_app, _shortcut, event| {
                fire(&handler_app, action, event.state)
            })
            .inspect_err(|error| {
                log::warn!(
                    "The system did not take the shortcut for {action:?} ({}): {error}",
                    shortcut
                )
            })
            .map_err(|error| error.to_string())
    });

    bindings(&plan, &outcomes)
}

/// Register the shortcuts of freshly saved Settings. The system may refuse
/// one that another application uses: Settings then goes back to the
/// accelerator that worked before, which is registered in its place, so
/// changing one shortcut cannot switch an action off. An action that took
/// another's old keys in the same save goes back to its own earlier one too.
pub(crate) fn register_saved(
    app: &tauri::AppHandle,
    storage: &LocalStorage,
    settings: &Settings,
    previous: &Settings,
) -> Result<UpdateSettingsResult, String> {
    let bindings = crate::register_shortcuts(app, settings).bindings;
    let (result, kept_settings) = fall_back(bindings, settings, previous);
    if !result.kept_shortcuts.is_empty() {
        storage
            .save_settings(&kept_settings)
            .map_err(|error| error.to_string())?;
        crate::register_shortcuts(app, &kept_settings);
    }
    Ok(result)
}

/// Settings with every refused accelerator replaced by the earlier one, and
/// the list of what was replaced. A restored accelerator may displace the
/// action that took it meanwhile, which goes back to its own earlier one in
/// turn, so the kept settings hold no conflict between Copywraith's own
/// actions and no action is quietly switched off.
fn fall_back(
    bindings: Vec<ShortcutBinding>,
    settings: &Settings,
    previous: &Settings,
) -> (UpdateSettingsResult, Settings) {
    let mut kept_settings = settings.clone();
    let mut kept_shortcuts: Vec<KeptShortcut> = Vec::new();

    // The actions going back to their earlier accelerator, with the one each
    // gives up: the refused ones start, and each restore below may displace
    // another action that took those keys in this round.
    let mut giving_up: Vec<(ShortcutAction, String)> = bindings
        .iter()
        .filter(|binding| binding.problem == Some(ShortcutProblem::Refused))
        .filter_map(|binding| {
            // An accelerator that was refused before this save has nothing to fall back to.
            let before = previous.shortcut(binding.action).trim();
            (before != binding.accelerator).then(|| (binding.action, binding.accelerator.clone()))
        })
        .collect();

    let mut next = 0;
    while next < giving_up.len() {
        let (action, given_up) = giving_up[next].clone();
        next += 1;
        let before = previous.shortcut(action).trim();
        kept_settings.set_shortcut(action, before);
        kept_shortcuts.push(KeptShortcut {
            action,
            refused: given_up,
            kept: before.to_string(),
        });
        let Ok(restored) = before.parse::<Shortcut>() else {
            continue;
        };
        // Whoever registered the restored keys in this round loses them and
        // goes back in turn. Only a problem-free binding holds a key: skipped
        // and refused ones were never given to the system and stay put.
        for binding in &bindings {
            if binding.problem.is_some()
                || binding.accelerator.parse::<Shortcut>().ok() != Some(restored)
                || giving_up
                    .iter()
                    .any(|(pending, _)| *pending == binding.action)
            {
                continue;
            }
            giving_up.push((binding.action, binding.accelerator.clone()));
        }
    }

    (UpdateSettingsResult { kept_shortcuts }, kept_settings)
}

fn fire(app: &tauri::AppHandle, action: ShortcutAction, state: ShortcutState) {
    // Popup shortcuts act on release, so a held key cannot close at once what
    // it just opened.
    match (action, state) {
        (ShortcutAction::TogglePopup, ShortcutState::Released) => {
            crate::paste::remember_frontmost_app(app);
            let _ = crate::toggle_popup(app, false, true);
        }
        (ShortcutAction::StarredPopup, ShortcutState::Released) => {
            crate::paste::remember_frontmost_app(app);
            let _ = crate::toggle_popup(app, true, true);
        }
        (ShortcutAction::PastePlaintext, ShortcutState::Released) => {
            crate::paste::remember_frontmost_app(app);
            crate::paste::paste_most_recent_plaintext(app);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::KeptShortcut;
    use tauri_plugin_global_shortcut::Code;

    fn settings(toggle: &str, starred: &str, plaintext: &str) -> Settings {
        Settings {
            shortcut_toggle_popup: toggle.into(),
            shortcut_starred_popup: starred.into(),
            shortcut_paste_plaintext: plaintext.into(),
            ..Settings::default()
        }
    }

    fn registered(settings: &Settings) -> Vec<ShortcutAction> {
        let plan = plan(settings);
        let mut taken = Vec::new();
        apply(&plan, |action, shortcut| {
            assert!(
                may_be_registered(&shortcut),
                "a key that types, moves or edits must not reach the system without a modifier"
            );
            taken.push(action);
            Ok(())
        });
        taken
    }

    fn refused_by_os(settings: &Settings, refused: &[&str]) -> Vec<Outcome> {
        let plan = plan(settings);
        apply(&plan, |action, _shortcut| {
            let accelerator = settings.shortcut(action).trim();
            if refused.contains(&accelerator) {
                Err("RegisterEventHotKey failed".into())
            } else {
                Ok(())
            }
        })
    }

    #[test]
    fn the_default_shortcuts_are_registered() {
        assert_eq!(
            registered(&Settings::default()),
            [
                ShortcutAction::TogglePopup,
                ShortcutAction::StarredPopup,
                ShortcutAction::PastePlaintext
            ]
        );
    }

    #[test]
    fn cmd_or_ctrl_means_command_on_a_mac_and_control_elsewhere() {
        let Intention::Register(shortcut) = plan(&Settings::default())[0].intention else {
            panic!("the default toggle shortcut must be registrable");
        };
        assert_eq!(shortcut.key, Code::KeyV);
        let command = if cfg!(target_os = "macos") {
            Modifiers::SUPER
        } else {
            Modifiers::CONTROL
        };
        assert_eq!(shortcut.mods, command | Modifiers::SHIFT);
    }

    #[test]
    fn an_empty_field_turns_the_shortcut_off() {
        let settings = settings("", "CmdOrCtrl+Shift+B", "  ");
        let plan = plan(&settings);
        assert_eq!(registered(&settings), [ShortcutAction::StarredPopup]);
        assert_eq!(
            bindings(&plan, &apply(&plan, |_, _| Ok(()))),
            [
                ShortcutBinding {
                    action: ShortcutAction::TogglePopup,
                    accelerator: String::new(),
                    problem: None,
                },
                ShortcutBinding {
                    action: ShortcutAction::StarredPopup,
                    accelerator: "CmdOrCtrl+Shift+B".into(),
                    problem: None,
                },
                ShortcutBinding {
                    action: ShortcutAction::PastePlaintext,
                    accelerator: String::new(),
                    problem: None,
                },
            ]
        );
    }

    #[test]
    fn a_key_that_types_moves_or_edits_needs_a_modifier() {
        // Taken literally, these would take V, capital V and Space from every application.
        let plan = plan(&settings("V", "Shift+V", "Space"));
        let problems: Vec<_> = plan
            .iter()
            .map(|planned| planned.intention.clone())
            .collect();
        assert_eq!(
            problems,
            [
                Intention::Skip(ShortcutProblem::BareKey),
                Intention::Skip(ShortcutProblem::BareKey),
                Intention::Skip(ShortcutProblem::BareKey),
            ]
        );
        assert_eq!(registered(&settings("V", "Shift+V", "Space")), Vec::new());

        for accelerator in ["Ctrl+V", "Alt+F5", "Super+Space", "Cmd+Shift+4", "Ctrl+Tab"] {
            assert_eq!(
                registered(&settings(accelerator, "", "")),
                [ShortcutAction::TogglePopup],
                "{accelerator}"
            );
        }
    }

    #[test]
    fn a_function_key_that_a_macro_keyboard_sends_stays_a_shortcut() {
        // F13 to F24 are sent by macro keyboards; alone they could be used before and still can.
        assert_eq!(
            registered(&settings("F13", "F24", "Shift+F9")),
            [
                ShortcutAction::TogglePopup,
                ShortcutAction::StarredPopup,
                ShortcutAction::PastePlaintext
            ]
        );
        assert!(plan(&settings("Escape", "CapsLock", "Numpad5"))
            .iter()
            .all(|planned| planned.intention == Intention::Skip(ShortcutProblem::BareKey)));
    }

    /// The list the popup's test reads as well, so both sides agree on every key in it.
    #[derive(serde::Deserialize)]
    struct Examples {
        alone: Vec<String>,
        needs_a_modifier: Vec<String>,
        with_a_modifier: Vec<String>,
    }

    #[test]
    fn the_same_examples_hold_here_and_in_the_popup() {
        let text = include_str!("shortcut_examples.json");
        let examples: Examples = serde_json::from_str(text).unwrap();
        for accelerator in &examples.alone {
            assert_eq!(
                registered(&settings(accelerator, "", "")),
                [ShortcutAction::TogglePopup],
                "{accelerator} may be taken on its own"
            );
        }
        for accelerator in &examples.needs_a_modifier {
            assert_eq!(
                plan(&settings(accelerator, "", ""))[0].intention,
                Intention::Skip(ShortcutProblem::BareKey),
                "{accelerator} needs a modifier"
            );
        }
        for accelerator in &examples.with_a_modifier {
            assert_eq!(
                registered(&settings(accelerator, "", "")),
                [ShortcutAction::TogglePopup],
                "{accelerator}"
            );
        }
    }

    #[test]
    fn an_accelerator_copywraith_cannot_read_is_named() {
        let plan = plan(&settings("paste", "Ctrl++B", "Meta+T"));
        assert_eq!(
            plan.iter()
                .map(|planned| planned.intention.clone())
                .collect::<Vec<_>>(),
            [
                Intention::Skip(ShortcutProblem::Invalid),
                Intention::Skip(ShortcutProblem::Invalid),
                // The in-process parser knows Super, Command and Cmd, but not Meta.
                Intention::Skip(ShortcutProblem::Invalid),
            ]
        );
    }

    #[test]
    fn the_later_of_two_equal_shortcuts_gives_way_however_it_is_spelled() {
        let settings = settings(" CmdOrCtrl+Shift+V ", "CMDORCTRL+shift+v", "Super+V");
        let plan = plan(&settings);
        assert_eq!(
            plan[1].intention,
            Intention::Skip(ShortcutProblem::DuplicateOf(ShortcutAction::TogglePopup))
        );
        assert_eq!(
            registered(&settings),
            [ShortcutAction::TogglePopup, ShortcutAction::PastePlaintext]
        );
    }

    #[test]
    fn the_plaintext_shortcut_is_compared_with_the_others() {
        let plan = plan(&settings("Ctrl+Alt+T", "Super+B", "ctrl+alt+t"));
        assert_eq!(
            plan[2].intention,
            Intention::Skip(ShortcutProblem::DuplicateOf(ShortcutAction::TogglePopup))
        );
    }

    #[test]
    fn a_shortcut_the_system_refuses_is_reported_and_leaves_the_rest_alone() {
        let settings = settings("Super+Q", "Ctrl+Alt+B", "Super+K");
        let plan = plan(&settings);
        let outcomes = refused_by_os(&settings, &["Ctrl+Alt+B"]);
        assert_eq!(
            outcomes,
            [Outcome::Registered, Outcome::Refused, Outcome::Registered,]
        );
        assert_eq!(
            bindings(&plan, &outcomes)[1],
            ShortcutBinding {
                action: ShortcutAction::StarredPopup,
                accelerator: "Ctrl+Alt+B".into(),
                problem: Some(ShortcutProblem::Refused),
            }
        );
    }

    #[test]
    fn every_refused_shortcut_blocks_only_itself() {
        let settings = settings("Super+Q", "Super+W", "Super+E");
        assert_eq!(
            refused_by_os(&settings, &["Super+Q", "Super+E"]),
            [Outcome::Refused, Outcome::Registered, Outcome::Refused]
        );
    }

    fn refused(action: ShortcutAction, accelerator: &str) -> ShortcutBinding {
        ShortcutBinding {
            action,
            accelerator: accelerator.into(),
            problem: Some(ShortcutProblem::Refused),
        }
    }

    fn accepted(action: ShortcutAction, accelerator: &str) -> ShortcutBinding {
        ShortcutBinding {
            action,
            accelerator: accelerator.into(),
            problem: None,
        }
    }

    #[test]
    fn a_refused_accelerator_goes_back_to_the_one_that_worked() {
        let previous = settings("Super+V", "CmdOrCtrl+Shift+B", "Super+T");
        let saved = settings("Super+V", "Super+Y", "Super+U");
        let bindings = vec![
            refused(ShortcutAction::TogglePopup, "Super+V"),
            refused(ShortcutAction::StarredPopup, "Super+Y"),
            refused(ShortcutAction::PastePlaintext, "Super+U"),
        ];
        let (result, kept_settings) = fall_back(bindings, &saved, &previous);

        assert_eq!(
            result.kept_shortcuts,
            [
                KeptShortcut {
                    action: ShortcutAction::StarredPopup,
                    refused: "Super+Y".into(),
                    kept: "CmdOrCtrl+Shift+B".into(),
                },
                KeptShortcut {
                    action: ShortcutAction::PastePlaintext,
                    refused: "Super+U".into(),
                    kept: "Super+T".into(),
                },
            ]
        );
        assert_eq!(kept_settings.shortcut_toggle_popup, "Super+V");
        assert_eq!(kept_settings.shortcut_starred_popup, "CmdOrCtrl+Shift+B");
        assert_eq!(kept_settings.shortcut_paste_plaintext, "Super+T");
    }

    #[test]
    fn an_action_that_was_off_stays_off_when_its_new_shortcut_is_refused() {
        let previous = settings("", "", "");
        let saved = settings("Super+Q", "", "");
        let (result, kept_settings) = fall_back(
            vec![refused(ShortcutAction::TogglePopup, "Super+Q")],
            &saved,
            &previous,
        );
        assert_eq!(result.kept_shortcuts.len(), 1);
        assert_eq!(result.kept_shortcuts[0].kept, "");
        assert_eq!(kept_settings.shortcut_toggle_popup, "");
    }

    #[test]
    fn nothing_falls_back_when_only_the_servers_changed() {
        // The accelerator was already refused before this save, so there is no earlier one to keep.
        let previous = settings("Super+Q", "Super+B", "Super+T");
        let bindings = vec![
            refused(ShortcutAction::TogglePopup, "Super+Q"),
            ShortcutBinding {
                action: ShortcutAction::StarredPopup,
                accelerator: "Super+B".into(),
                problem: None,
            },
            ShortcutBinding {
                action: ShortcutAction::PastePlaintext,
                accelerator: "V".into(),
                problem: Some(ShortcutProblem::BareKey),
            },
        ];
        let (result, kept_settings) = fall_back(bindings, &previous, &previous);
        assert_eq!(result, UpdateSettingsResult::default());
        assert_eq!(
            kept_settings.shortcut(ShortcutAction::TogglePopup),
            "Super+Q"
        );
        assert_eq!(
            kept_settings.shortcut(ShortcutAction::StarredPopup),
            "Super+B"
        );
        assert_eq!(
            kept_settings.shortcut(ShortcutAction::PastePlaintext),
            "Super+T"
        );
    }

    #[test]
    fn a_restored_accelerator_takes_back_the_action_that_took_it() {
        // Toggle was Super+X and Starred was Super+Y. The save gives Toggle
        // Super+Z, which the system refuses, and Starred takes Super+X: both
        // go back, for Starred would otherwise lose Super+X to the restore.
        let previous = settings("Super+X", "Super+Y", "");
        let saved = settings("Super+Z", "Super+X", "");
        let bindings = vec![
            refused(ShortcutAction::TogglePopup, "Super+Z"),
            accepted(ShortcutAction::StarredPopup, "Super+X"),
        ];
        let (result, kept_settings) = fall_back(bindings, &saved, &previous);

        assert_eq!(
            result.kept_shortcuts,
            [
                KeptShortcut {
                    action: ShortcutAction::TogglePopup,
                    refused: "Super+Z".into(),
                    kept: "Super+X".into(),
                },
                KeptShortcut {
                    action: ShortcutAction::StarredPopup,
                    refused: "Super+X".into(),
                    kept: "Super+Y".into(),
                },
            ]
        );
        assert_eq!(kept_settings.shortcut_toggle_popup, "Super+X");
        assert_eq!(kept_settings.shortcut_starred_popup, "Super+Y");
        // The assignment the save falls back to must itself register without
        // a conflict between Copywraith's own actions.
        assert_eq!(
            registered(&kept_settings),
            [ShortcutAction::TogglePopup, ShortcutAction::StarredPopup]
        );
    }

    #[test]
    fn a_restore_displaces_actions_down_a_whole_chain() {
        // Toggle gives up Super+X for a refused Super+Z, Starred takes
        // Super+X, Paste takes Super+Y: every displaced action goes back in
        // turn, down to Paste's own earlier accelerator.
        let previous = settings("Super+X", "Super+Y", "Super+W");
        let saved = settings("Super+Z", "Super+X", "Super+Y");
        let bindings = vec![
            refused(ShortcutAction::TogglePopup, "Super+Z"),
            accepted(ShortcutAction::StarredPopup, "Super+X"),
            accepted(ShortcutAction::PastePlaintext, "Super+Y"),
        ];
        let (result, kept_settings) = fall_back(bindings, &saved, &previous);

        assert_eq!(
            result.kept_shortcuts,
            [
                KeptShortcut {
                    action: ShortcutAction::TogglePopup,
                    refused: "Super+Z".into(),
                    kept: "Super+X".into(),
                },
                KeptShortcut {
                    action: ShortcutAction::StarredPopup,
                    refused: "Super+X".into(),
                    kept: "Super+Y".into(),
                },
                KeptShortcut {
                    action: ShortcutAction::PastePlaintext,
                    refused: "Super+Y".into(),
                    kept: "Super+W".into(),
                },
            ]
        );
        assert_eq!(
            registered(&kept_settings),
            [
                ShortcutAction::TogglePopup,
                ShortcutAction::StarredPopup,
                ShortcutAction::PastePlaintext
            ]
        );
    }

    #[test]
    fn an_unrelated_new_accelerator_survives_a_fall_back() {
        // Paste's new Super+U touches nothing the fallback restores, so it
        // stays and is not reported.
        let previous = settings("Super+V", "Super+B", "Super+T");
        let saved = settings("Super+Z", "Super+V", "Super+U");
        let bindings = vec![
            refused(ShortcutAction::TogglePopup, "Super+Z"),
            accepted(ShortcutAction::StarredPopup, "Super+V"),
            accepted(ShortcutAction::PastePlaintext, "Super+U"),
        ];
        let (result, kept_settings) = fall_back(bindings, &saved, &previous);

        assert_eq!(
            result.kept_shortcuts,
            [
                KeptShortcut {
                    action: ShortcutAction::TogglePopup,
                    refused: "Super+Z".into(),
                    kept: "Super+V".into(),
                },
                KeptShortcut {
                    action: ShortcutAction::StarredPopup,
                    refused: "Super+V".into(),
                    kept: "Super+B".into(),
                },
            ]
        );
        assert_eq!(kept_settings.shortcut_paste_plaintext, "Super+U");
        assert_eq!(
            registered(&kept_settings),
            [
                ShortcutAction::TogglePopup,
                ShortcutAction::StarredPopup,
                ShortcutAction::PastePlaintext
            ]
        );
    }

    #[test]
    fn a_displaced_action_that_was_off_before_goes_back_to_off() {
        let previous = settings("Super+V", "", "");
        let saved = settings("Super+Z", "Super+V", "");
        let bindings = vec![
            refused(ShortcutAction::TogglePopup, "Super+Z"),
            accepted(ShortcutAction::StarredPopup, "Super+V"),
        ];
        let (result, kept_settings) = fall_back(bindings, &saved, &previous);

        assert_eq!(
            result.kept_shortcuts,
            [
                KeptShortcut {
                    action: ShortcutAction::TogglePopup,
                    refused: "Super+Z".into(),
                    kept: "Super+V".into(),
                },
                KeptShortcut {
                    action: ShortcutAction::StarredPopup,
                    refused: "Super+V".into(),
                    kept: String::new(),
                },
            ]
        );
        assert_eq!(kept_settings.shortcut_starred_popup, "");
        assert_eq!(registered(&kept_settings), [ShortcutAction::TogglePopup]);
    }

    #[test]
    fn an_action_that_never_registered_is_not_displaced() {
        // Paste shares Starred's new key but is skipped as a duplicate, so it
        // holds no key for the restore to take: only Starred goes back.
        let previous = settings("Super+V", "Super+B", "Super+W");
        let saved = settings("Super+Z", "Super+V", "Super+V");
        let plan = plan(&saved);
        assert_eq!(
            plan[2].intention,
            Intention::Skip(ShortcutProblem::DuplicateOf(ShortcutAction::StarredPopup))
        );
        let outcomes = refused_by_os(&saved, &["Super+Z"]);
        let (result, kept_settings) = fall_back(bindings(&plan, &outcomes), &saved, &previous);

        assert_eq!(
            result.kept_shortcuts,
            [
                KeptShortcut {
                    action: ShortcutAction::TogglePopup,
                    refused: "Super+Z".into(),
                    kept: "Super+V".into(),
                },
                KeptShortcut {
                    action: ShortcutAction::StarredPopup,
                    refused: "Super+V".into(),
                    kept: "Super+B".into(),
                },
            ]
        );
        assert_eq!(kept_settings.shortcut_paste_plaintext, "Super+V");
        assert_eq!(
            registered(&kept_settings),
            [ShortcutAction::TogglePopup, ShortcutAction::StarredPopup]
        );
    }

    #[test]
    fn a_skipped_accelerator_is_never_given_to_the_system() {
        let settings = settings("V", "Ctrl+K", "ctrl+k");
        let plan = plan(&settings);
        let mut offered = Vec::new();
        let outcomes = apply(&plan, |action, shortcut| {
            assert_eq!(shortcut.key, Code::KeyK, "only a guarded key is offered");
            offered.push(action);
            Ok(())
        });
        assert_eq!(offered, [ShortcutAction::StarredPopup]);
        assert_eq!(
            bindings(&plan, &outcomes)
                .iter()
                .map(|binding| binding.problem)
                .collect::<Vec<_>>(),
            [
                Some(ShortcutProblem::BareKey),
                None,
                Some(ShortcutProblem::DuplicateOf(ShortcutAction::StarredPopup)),
            ]
        );
    }
}
