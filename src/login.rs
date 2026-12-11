use super::{fs, steam_age, steam_signed_in, Bottle, Command, Path, Res, SHORTCUT_ENV};
use std::io::{self, IsTerminal, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::MetadataExt;
use std::time::Duration;

enum Choice {
    Retry,
    Launch,
    Cancel,
}

fn timeout_choice() -> Res<Choice> {
    if io::stdin().is_terminal() {
        loop {
            eprint!("[r] Retry, [l] Launch anyway, [c] Cancel: ");
            io::stderr().flush().map_err(|e| e.to_string())?;
            let mut line = String::new();
            if io::stdin()
                .read_line(&mut line)
                .map_err(|e| e.to_string())?
                == 0
            {
                return Ok(Choice::Cancel);
            }
            match line.trim().to_ascii_lowercase().as_str() {
                "r" | "retry" => return Ok(Choice::Retry),
                "l" | "launch" => return Ok(Choice::Launch),
                "c" | "cancel" => return Ok(Choice::Cancel),
                _ => continue,
            }
        }
    }
    if std::env::var_os(SHORTCUT_ENV).is_some() {
        let script = r#"try
return button returned of (display dialog "Steam has not confirmed sign-in after two minutes. Check the Steam window, or launch anyway for offline play." with title "Corkscrew" buttons {"Cancel", "Launch anyway", "Retry"} default button "Retry" cancel button "Cancel")
on error number -128
return "Cancel"
end try"#;
        let output = Command::new("/usr/bin/osascript")
            .args(["-e", script])
            .output()
            .map_err(|e| format!("couldn't show the Steam sign-in dialog: {e}"))?;
        return match String::from_utf8_lossy(&output.stdout).trim() {
            "Retry" if output.status.success() => Ok(Choice::Retry),
            "Launch anyway" if output.status.success() => Ok(Choice::Launch),
            "Cancel" if output.status.success() => Ok(Choice::Cancel),
            _ => Err(format!(
                "couldn't show the Steam sign-in dialog: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )),
        };
    }
    // Preserve unattended CLI launches and offline use.
    Ok(Choice::Launch)
}

fn poll(
    mut ready: impl FnMut() -> bool,
    mut sleep: impl FnMut(u64),
    mut waiting: impl FnMut(),
    mut timeout: impl FnMut() -> Res<Choice>,
) -> Res<()> {
    if ready() {
        return Ok(());
    }
    loop {
        waiting();
        for _ in 0..120 {
            sleep(1);
            if ready() {
                // Steam's library needs a moment after a new sign-in.
                sleep(3);
                return Ok(());
            }
        }
        match timeout()? {
            Choice::Retry => continue,
            Choice::Launch => return Ok(()),
            Choice::Cancel => return Err("game launch cancelled".into()),
        }
    }
}

pub(super) fn wait(
    b: &Bottle,
    path: &Path,
    previous: Option<&fs::Metadata>,
    log: &fs::File,
) -> Res<()> {
    let report = |message: &str| {
        eprintln!("{message}");
        let _ = writeln!(&mut &*log, "Corkscrew: {message}");
    };
    let ready = || {
        let mut file = fs::File::open(path).ok()?;
        let meta = file.metadata().ok()?;
        if meta.modified().ok()?.elapsed().ok()?.as_secs() > steam_age(b)? {
            return None;
        }
        // A cold start can append to the previous log or rotate it.
        if let Some(old) = previous
            .filter(|m| m.dev() == meta.dev() && m.ino() == meta.ino() && m.len() <= meta.len())
        {
            file.seek(SeekFrom::Start(old.len())).ok()?;
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).ok()?;
        Some(steam_signed_in(&String::from_utf8_lossy(&bytes)))
    };
    let result = poll(
        || ready() == Some(true),
        |s| std::thread::sleep(Duration::from_secs(s)),
        || {
            report(&format!(
                "Waiting for Steam sign-in in '{}'. Check the Steam window.",
                b.name
            ));
            if std::env::var_os(SHORTCUT_ENV).is_some() && !io::stdin().is_terminal() {
                let _ = Command::new("/usr/bin/osascript").args(["-e", r#"display notification "Waiting for Steam sign-in. Check the Steam window." with title "Corkscrew""#]).status();
            }
        },
        || {
            report("Steam has not confirmed sign-in after two minutes.");
            let choice = timeout_choice()?;
            if matches!(choice, Choice::Launch) {
                report("Launching without Steam sign-in confirmation.");
            }
            Ok(choice)
        },
    );
    if let Err(e) = &result {
        report(e);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn signed_in_immediately_skips_wait() {
        poll(|| true, |_| panic!(), || panic!(), || panic!()).unwrap();
    }

    #[test]
    fn retry_then_sign_in() {
        let seconds = Cell::new(0);
        let mut notices = 0;
        let mut timeouts = 0;
        poll(
            || seconds.get() >= 125,
            |s| seconds.set(seconds.get() + s),
            || notices += 1,
            || {
                timeouts += 1;
                Ok(Choice::Retry)
            },
        )
        .unwrap();
        assert_eq!((seconds.get(), notices, timeouts), (128, 2, 1));
    }

    #[test]
    fn timeout_can_launch_offline_or_cancel() {
        for cancel in [true, false] {
            let mut elapsed = 0;
            let result = poll(
                || false,
                |s| elapsed += s,
                || {},
                || {
                    Ok(if cancel {
                        Choice::Cancel
                    } else {
                        Choice::Launch
                    })
                },
            );
            assert_eq!(elapsed, 120);
            assert_eq!(result.is_err(), cancel);
        }
    }
}
