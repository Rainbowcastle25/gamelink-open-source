//! Desktop launch host effects. Policy and injectable Manager test hooks remain
//! at the Manager boundary; there is only one production platform launcher.
use serde_json::{json, Value};
#[cfg(not(windows))]
use std::ffi::{OsStr, OsString};

pub fn dispatch(method: &str, value: Value) -> Result<Value, String> {
    let text = |key| {
        value
            .get(key)
            .and_then(Value::as_str)
            .ok_or("invalid launch request".to_owned())
    };
    match method {
        "launch.program" => program(text("exe")?, text("args")?)?,
        "launch.uri" => uri(text("uri")?)?,
        _ => return Err("unknown launch method".into()),
    }
    Ok(json!(null))
}

/// Split Linux launch options the way a shell would, without running one:
/// quotes group words and a backslash escapes the next character.
#[cfg(any(not(windows), test))]
pub(crate) fn split_args(args: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut chars = args.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, c) if c.is_whitespace() => out.extend(word.take()),
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (Some(q), c) if c == q => quote = None,
            // Inside double quotes a backslash only escapes a quote or itself.
            (None, '\\') | (Some('"'), '\\')
                if quote.is_none() || matches!(chars.peek(), Some('"' | '\\')) =>
            {
                word.get_or_insert_default().push(chars.next().unwrap_or(c));
            }
            _ => word.get_or_insert_default().push(c),
        }
    }
    if quote.is_some() {
        return Err("the launch options have a quote that is never closed".into());
    }
    out.extend(word);
    Ok(out)
}

/// The environment for a game started from the AppImage. Its launcher points
/// library, Python and GTK variables into the image; the game needs the
/// system's own. Values the player set themselves are kept.
#[cfg(not(windows))]
fn game_environment(
    env: std::collections::BTreeMap<OsString, OsString>,
) -> std::collections::BTreeMap<OsString, OsString> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let Some(image) = env
        .get(OsStr::new("APPDIR"))
        .map(|dir| dir.as_bytes().to_vec())
        .map(|mut dir| {
            while dir.last() == Some(&b'/') {
                dir.pop();
            }
            dir
        })
        .filter(|dir| !dir.is_empty())
    else {
        return env;
    };
    let inside = |path: &[u8]| {
        path.strip_prefix(image.as_slice())
            .is_some_and(|rest| rest.is_empty() || rest[0] == b'/')
    };
    env.into_iter()
        .filter_map(|(name, value)| {
            if matches!(
                name.to_str(),
                // Set by the launcher and its GTK hook, without a path to match.
                Some(
                    "APPDIR"
                        | "APPIMAGE"
                        | "ARGV0"
                        | "OWD"
                        | "PYTHONDONTWRITEBYTECODE"
                        | "GTK_THEME"
                )
            ) {
                return None;
            }
            let entries: Vec<_> = value.as_bytes().split(|&b| b == b':').collect();
            if !entries.iter().any(|entry| inside(entry)) {
                return Some((name, value));
            }
            // An empty entry would mean the current directory to the loader.
            let kept: Vec<_> = entries
                .into_iter()
                .filter(|entry| !entry.is_empty() && !inside(entry))
                .collect();
            (!kept.is_empty()).then(|| (name, OsString::from_vec(kept.join(&b':'))))
        })
        .collect()
}

#[cfg(not(windows))]
fn program(exe: &str, args: &str) -> Result<(), String> {
    let mut child = std::process::Command::new(exe)
        .args(split_args(args)?)
        .env_clear()
        .envs(game_environment(std::env::vars_os().collect()))
        .current_dir(
            std::path::Path::new(exe)
                .parent()
                .unwrap_or(std::path::Path::new(".")),
        )
        .spawn()
        .map_err(|_| "could not open the configured program")?;
    // Reap without blocking the UI. The game remains independent of GameLink.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}
#[cfg(not(windows))]
fn uri(_: &str) -> Result<(), String> {
    Err("opening a game link is only supported on Windows".into())
}

#[cfg(windows)]
fn program(exe: &str, args: &str) -> Result<(), String> {
    shell(
        exe,
        Some(args),
        std::path::Path::new(exe).parent().and_then(|p| p.to_str()),
    )
}
#[cfg(windows)]
fn uri(uri: &str) -> Result<(), String> {
    shell(uri, None, None)
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn shell(file: &str, args: Option<&str>, dir: Option<&str>) -> Result<(), String> {
    use windows::{
        core::PCWSTR,
        Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    };
    fn wide(s: &str) -> Result<Vec<u16>, String> {
        if s.contains('\0') {
            return Err("invalid launch request".into());
        }
        Ok(s.encode_utf16().chain(Some(0)).collect())
    }
    let verb = wide("open")?;
    let file = wide(file)?;
    let args = args.filter(|s| !s.is_empty()).map(wide).transpose()?;
    let dir = dir.map(wide).transpose()?;
    let pointer = |v: &Option<Vec<u16>>| v.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr()));
    // ShellExecute preserves raw Windows arguments, shortcuts and visible batch consoles.
    let result = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            pointer(&args),
            pointer(&dir),
            SW_SHOWNORMAL,
        )
    };
    if result.0 as isize <= 32 {
        Err("could not open the configured program".into())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_and_backslashes_group_launch_options() {
        for (args, expected) in [
            ("", vec![]),
            (" one\t two\n", vec!["one", "two"]),
            (
                r#"-l "My Pack" -s 127.0.0.1:20000"#,
                vec!["-l", "My Pack", "-s", "127.0.0.1:20000"],
            ),
            (r#"-l 'Rain'"'"'s Pack'"#, vec!["-l", "Rain's Pack"]),
            (r"My\ Pack \'x\\", vec!["My Pack", r"'x\"]),
            (r#""a \"b\" \n \\""#, vec![r#"a "b" \n \"#]),
            (r#"'a\b' "" x"#, vec![r"a\b", "", "x"]),
        ] {
            assert_eq!(split_args(args).unwrap(), expected, "{args}");
        }
        for args in ["-l \"My Pack", "it's", "\"a\\\""] {
            assert!(split_args(args).is_err(), "{args}");
        }
    }

    #[test]
    #[cfg(not(windows))]
    fn game_environment_drops_the_appimage_and_keeps_the_players_values() {
        let env = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect::<std::collections::BTreeMap<OsString, OsString>>()
        };
        let image = "/tmp/.mount_GameLiAbC";
        let list = |rest: &str| format!("{image}/usr/lib/:{image}/lib64:{rest}");
        let input = env(&[
            ("APPDIR", image),
            ("APPIMAGE", "/home/player/GameLink.AppImage"),
            ("ARGV0", "GameLink"),
            ("OWD", "/home/player"),
            ("LD_LIBRARY_PATH", &list("/opt/player/lib:")),
            ("PATH", &list("/usr/local/bin:/usr/bin")),
            ("XDG_DATA_DIRS", &list("/usr/share::/home/player/share")),
            ("QT_PLUGIN_PATH", &list("")),
            ("PERLLIB", &list("")),
            ("PYTHONHOME", &format!("{image}/usr/")),
            ("PYTHONPATH", &format!("{image}/usr/share/pyshared/:")),
            ("PYTHONDONTWRITEBYTECODE", "1"),
            ("GIO_MODULE_DIR", &format!("{image}//usr/lib/gio/modules")),
            ("GTK_THEME", "Adwaita:dark"),
            ("GDK_BACKEND", "wayland"),
            ("HOME", "/home/player"),
            ("WEBSITE", "https://example.com:8080"),
            ("SIMILAR", "/tmp/.mount_GameLiAbCdef/lib"),
            ("EMPTY_ENTRIES", ":/a::"),
        ]);
        assert_eq!(
            game_environment(input),
            env(&[
                ("LD_LIBRARY_PATH", "/opt/player/lib"),
                ("PATH", "/usr/local/bin:/usr/bin"),
                ("XDG_DATA_DIRS", "/usr/share:/home/player/share"),
                ("GDK_BACKEND", "wayland"),
                ("HOME", "/home/player"),
                ("WEBSITE", "https://example.com:8080"),
                ("SIMILAR", "/tmp/.mount_GameLiAbCdef/lib"),
                ("EMPTY_ENTRIES", ":/a::"),
            ])
        );
        // Outside an AppImage nothing changes, including a chosen theme.
        let installed = env(&[("GTK_THEME", "Adwaita"), ("LD_LIBRARY_PATH", "/a:")]);
        assert_eq!(game_environment(installed.clone()), installed);
        let root = env(&[("APPDIR", "/"), ("PATH", "/usr/bin")]);
        assert_eq!(game_environment(root.clone()), root);
    }

    #[test]
    #[cfg(not(windows))]
    fn quoted_arguments_and_working_directory() {
        let d = tempfile::tempdir().unwrap();
        let exe = script(
            &d,
            "printf '%s\\n' \"$PWD\" \"$@\" > args.tmp; mv args.tmp args",
        );
        start(&exe, " one\t two\n\"three four\" ");
        assert_eq!(
            output(&d.path().join("args")),
            format!("{}\none\ntwo\nthree four\n", d.path().display())
        );
    }

    #[cfg(not(windows))]
    pub(super) fn script(dir: &tempfile::TempDir, body: &str) -> String {
        use std::{fs, os::unix::fs::PermissionsExt};
        let exe = dir.path().join("game");
        fs::write(&exe, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o700)).unwrap();
        exe.to_str().unwrap().to_owned()
    }

    /// Another test may fork while `script` still has the file open for
    /// writing. Until that child execs, Linux refuses to run it (ETXTBSY).
    #[cfg(not(windows))]
    pub(super) fn start(exe: &str, args: &str) {
        let mut result = Ok(Value::Null);
        for _ in 0..200 {
            result = dispatch("launch.program", json!({"exe":exe,"args":args}));
            if result.is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(result, Ok(Value::Null));
    }

    #[cfg(not(windows))]
    pub(super) fn output(path: &std::path::Path) -> String {
        for _ in 0..500 {
            if let Ok(text) = std::fs::read_to_string(path) {
                return text;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the program did not run");
    }
}

#[cfg(test)]
mod dispatch_tests {
    use super::*;

    #[test]
    fn rejects_unknown_methods_and_malformed_requests() {
        assert_eq!(
            dispatch("launch.nope", json!({})).unwrap_err(),
            "unknown launch method"
        );
        for (method, input) in [
            ("launch.program", json!({})),
            ("launch.program", json!({"exe":"x"})),
            ("launch.program", json!({"exe":1,"args":""})),
            ("launch.uri", json!({})),
            ("launch.uri", json!({"uri":5})),
        ] {
            assert_eq!(
                dispatch(method, input).unwrap_err(),
                "invalid launch request"
            );
        }
    }

    #[test]
    #[cfg(not(windows))]
    fn uri_launch_is_windows_only() {
        assert_eq!(
            dispatch("launch.uri", json!({"uri":"minecraft://connect"})).unwrap_err(),
            "opening a game link is only supported on Windows"
        );
    }

    #[test]
    #[cfg(not(windows))]
    fn program_launch_reports_unstartable_programs() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        assert_eq!(
            dispatch(
                "launch.program",
                json!({"exe":missing,"args":"--connect 127.0.0.1:1"})
            )
            .unwrap_err(),
            "could not open the configured program"
        );
        // A non-executable file is not startable either.
        let plain = dir.path().join("plain");
        std::fs::write(&plain, "text").unwrap();
        assert_eq!(
            dispatch("launch.program", json!({"exe":plain,"args":""})).unwrap_err(),
            "could not open the configured program"
        );
    }

    #[test]
    #[cfg(not(windows))]
    fn program_launch_succeeds_and_passes_no_arguments_for_empty_args() {
        use super::tests::{output, script, start};
        let dir = tempfile::tempdir().unwrap();
        let exe = script(&dir, "printf 'argc=%s\\n' \"$#\" > out.tmp; mv out.tmp out");
        start(&exe, "");
        assert_eq!(output(&dir.path().join("out")), "argc=0\n");
    }

    // Ported from tests/testsupport/client TestLaunchPassesArguments: the real
    // ShellExecute path hands the connect arguments to the program.
    #[test]
    #[cfg(windows)]
    fn shell_execute_passes_arguments_to_a_batch_file() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("args.txt");
        let bat = dir.path().join("game.bat");
        let script = format!("@echo off\r\necho %*> \"{}\"\r\nexit\r\n", out.display());
        std::fs::write(&bat, script).unwrap();
        dispatch(
            "launch.program",
            json!({"exe":bat,"args":"--mp-connect 127.0.0.1:34198"}),
        )
        .unwrap();
        for _ in 0..100 {
            if let Ok(text) = std::fs::read_to_string(&out) {
                if !text.is_empty() {
                    assert_eq!(text.trim(), "--mp-connect 127.0.0.1:34198");
                    return;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("the program was not started, or did not receive its arguments");
    }

    #[test]
    #[cfg(windows)]
    fn embedded_nul_is_rejected_before_calling_the_shell() {
        assert_eq!(
            dispatch("launch.program", json!({"exe":"a\u{0}b","args":""})).unwrap_err(),
            "invalid launch request"
        );
        assert_eq!(
            dispatch("launch.program", json!({"exe":"C:\\a.exe","args":"a\u{0}"})).unwrap_err(),
            "invalid launch request"
        );
        assert_eq!(
            dispatch("launch.uri", json!({"uri":"x\u{0}"})).unwrap_err(),
            "invalid launch request"
        );
    }
}
