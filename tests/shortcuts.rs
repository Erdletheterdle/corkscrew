use std::fs;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const STEAM: &str = "bottles/test/drive_c/Program Files (x86)/Steam";
const STAMP: &str = "Contents/Resources/corkscrew-engine";

struct Fixture(PathBuf);

impl Fixture {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!("corkscrew-{label}-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let f = Self(root);
        f.write("bottles/test/system.reg", "");
        f.write("bottles/test/corkscrew.conf", "engine=fixture\n");
        f.write(&format!("{STEAM}/steam.exe"), "");
        f.write(
            &format!("{STEAM}/steamapps/appmanifest_42.acf"),
            "\"appid\" \"42\"\n\"name\" \"Test Game\"\n",
        );
        fs::create_dir_all(f.0.join("template-test/Test.app/Contents/Frameworks")).unwrap();
        for (path, contents) in [
            ("bin/wine", "#!/bin/sh\nexit 0\n"),
            ("bin/wineserver", ""),
            ("lib/wine/x86_64-unix/ntdll.so", "one"),
        ] {
            let p = f.engine().join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, contents).unwrap();
        }
        fs::set_permissions(
            f.engine().join("bin/wine"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        f
    }

    fn write(&self, relative: &str, s: &str) {
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, s).unwrap();
    }

    fn engine(&self) -> PathBuf {
        self.0.join("engines/fixture/wswine.bundle")
    }
    fn app(&self) -> PathBuf {
        self.0.join("Applications/Test Game.app")
    }
    fn command(&self, program: &Path) -> Command {
        let mut cmd = Command::new(program);
        cmd.env("CORKSCREW_ROOT", &self.0)
            .env("HOME", &self.0)
            .env_remove("CORKSCREW_SHORTCUT");
        let mut paths = vec![self.0.join("tools")];
        paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
        cmd.env("PATH", std::env::join_paths(paths).unwrap());
        cmd
    }
    fn build(&self) -> Output {
        self.command(Path::new(env!("CARGO_BIN_EXE_corkscrew")))
            .args(["shortcut", "test", "42"])
            .output()
            .unwrap()
    }
    fn launch(&self) -> Output {
        self.command(&self.app().join("Contents/MacOS/launch"))
            .output()
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn success(out: Output) {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn interrupted_legacy_swap_recovers_even_when_next_build_fails() {
    let f = Fixture::new("recover");
    success(f.build());
    let old = f.app().with_file_name(".Test Game.app.old");
    fs::rename(f.app(), &old).unwrap();
    fs::remove_file(f.engine().join("bin/wine")).unwrap();
    assert!(!f.build().status.success());
    assert!(f.app().join("Contents/MacOS/launch").is_file());
    assert!(!old.exists());
}

#[test]
fn foreign_backup_is_preserved() {
    let f = Fixture::new("foreign");
    let old = f.app().with_file_name(".Test Game.app.old");
    fs::create_dir_all(&old).unwrap();
    fs::write(old.join("keep"), "mine").unwrap();
    assert!(!f.build().status.success());
    assert!(old.join("keep").is_file());
    assert!(!f.app().exists());
}

#[test]
fn concurrent_rebuilds_install_one_complete_bundle() {
    let f = Fixture::new("concurrent");
    std::thread::scope(|scope| {
        let first = scope.spawn(|| f.build());
        success(f.build());
        success(first.join().unwrap());
    });
    success(f.launch());
    assert_eq!(fs::read_dir(f.app().parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn dock_launcher_refreshes_changed_engine_and_preserves_icon_and_settings() {
    let f = Fixture::new("upgrade");
    success(f.build());
    let app = f.app();
    let lib = "lib/wine/x86_64-unix/ntdll.so";
    let icon = app.join("Contents/Resources/AppIcon.icns");
    fs::write(&icon, b"icon").unwrap();
    let conf = "engine=fixture\ngame.42.renderer=dxmt\n";
    f.write("bottles/test/corkscrew.conf", conf);
    let original = fs::metadata(&app).unwrap().ino();
    success(f.launch());
    assert_eq!(fs::metadata(&app).unwrap().ino(), original);
    fs::write(f.engine().join("replacement"), "two").unwrap();
    fs::rename(f.engine().join("replacement"), f.engine().join(lib)).unwrap();
    assert_eq!(
        fs::read_to_string(app.join("Contents").join(lib)).unwrap(),
        "one"
    );
    success(f.launch());
    assert_eq!(
        fs::read_to_string(app.join("Contents").join(lib)).unwrap(),
        "two"
    );
    assert_ne!(fs::metadata(&app).unwrap().ino(), original);
    assert_eq!(fs::read_to_string(icon).unwrap(), "icon");
    assert_eq!(
        fs::read_to_string(f.0.join("bottles/test/corkscrew.conf")).unwrap(),
        conf
    );
}

#[test]
fn unstamped_launcher_migrates_and_failed_refresh_preserves_previous_bundle() {
    let f = Fixture::new("migrate");
    success(f.build());
    let app = f.app();
    fs::remove_file(app.join(STAMP)).unwrap();
    success(f.launch());
    let stamp = fs::read_to_string(app.join(STAMP)).unwrap();
    let inode = fs::metadata(&app).unwrap().ino();
    symlink("missing", f.engine().join("lib/wine/x86_64-unix/broken")).unwrap();
    assert!(!f.launch().status.success());
    assert_eq!(fs::metadata(&app).unwrap().ino(), inode);
    assert_eq!(fs::read_to_string(app.join(STAMP)).unwrap(), stamp);
}

#[test]
fn direct_game_uses_icon_loader_on_cold_start_and_running_steam_host_on_warm_start() {
    let f = Fixture::new("direct");
    let wine = r#"#!/bin/sh
case "$1" in
  *steam.exe)
    touch "$CORKSCREW_ROOT/running"
    printf 'Client version: 2\nSetLoginState: Success\n' >> "$(dirname "$1")/logs/steamui_login.txt"
    ;;
  *) printf '%s\n%s\n%s\n' "$0" "$SteamAppId" "$1" > "$CORKSCREW_ROOT/last-game" ;;
esac
"#;
    fs::write(f.engine().join("bin/wine"), wine).unwrap();
    f.write(
        "tools/ps",
        r#"#!/bin/sh
test -f "$CORKSCREW_ROOT/running" || exit 0
case "$*" in
  *-p*) echo 'corkscrew steam test --wait' ;;
  *) echo "00:42 $CORKSCREW_ROOT/bottles/test/drive_c/Program Files (x86)/Steam/steam.exe" ;;
esac
"#,
    );
    fs::set_permissions(f.0.join("tools/ps"), fs::Permissions::from_mode(0o755)).unwrap();
    f.write(
        "bottles/test/corkscrew.conf",
        "engine=fixture\nexe.42=C:\\Game.exe\n",
    );
    f.write("bottles/test/drive_c/Game.exe", "");
    f.write(
        &format!("{STEAM}/logs/steamui_login.txt"),
        "Client version: 1\nSetLoginState: Success\n",
    );
    success(f.build());
    success(f.launch());
    let last_game = f.0.join("last-game");
    let record = fs::read_to_string(&last_game).unwrap();
    assert!(
        record.contains("/Test Game.app/Contents/MacOS/wine\n42\nC:\\Game.exe\n"),
        "{record}"
    );
    let host = f.0.join("Applications/Corkscrew.app");
    fs::rename(f.app(), &host).unwrap();
    success(f.build());
    f.write(
        "bottles/test/steam-app",
        &format!("{}\n12345\n", host.display()),
    );
    success(f.launch());
    let record = fs::read_to_string(&last_game).unwrap();
    assert!(
        record.contains("/Corkscrew.app/Contents/MacOS/wine\n42\nC:\\Game.exe\n"),
        "{record}"
    );
    fs::remove_file(host.join(STAMP)).unwrap();
    fs::remove_file(&last_game).unwrap();
    let refused = f.launch();
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("quit Steam"));
    assert!(!last_game.exists());
}

// Under a custom root the user's real apps are neither used nor made, even
// one that looks like this bottle's Steam host.
#[test]
fn custom_root_ignores_installed_apps() {
    let f = Fixture::new("isolated");
    fs::write(
        f.engine().join("bin/wine"),
        "#!/bin/sh\nprintf '%s\\n' \"$0\" > \"$CORKSCREW_ROOT/last-run\"\n",
    )
    .unwrap();
    f.write("tools/ps", "#!/bin/sh\nexit 0\n");
    fs::set_permissions(f.0.join("tools/ps"), fs::Permissions::from_mode(0o755)).unwrap();
    let host = "Applications/Corkscrew.app/Contents";
    f.write(
        &format!("{host}/Resources/corkscrew-launch"),
        "/nowhere/corkscrew\nsteam\ntest\n--wait\n",
    );
    f.write(&format!("{host}/MacOS/wine"), "#!/bin/sh\nexit 1\n");
    success(
        f.command(Path::new(env!("CARGO_BIN_EXE_corkscrew")))
            .args(["steam", "test"])
            .output()
            .unwrap(),
    );
    let record = f.0.join("last-run");
    for _ in 0..50 {
        if record.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!(
        fs::read_to_string(&record).unwrap().trim(),
        f.engine().join("bin/wine").display().to_string()
    );
    assert!(!f.app().exists());
}

// A stand-in for macOS's `open`: runs the app's launcher with the same
// environment, in the background unless -W, and like `open -W` reports
// success whatever the app did.
const OPEN: &str = r#"#!/bin/sh
wait=0
while :; do case "$1" in -W) wait=1; shift ;; -g) shift ;; *) break ;; esac; done
app=$1; shift
[ "$1" = --args ] && shift
if [ $wait = 1 ]; then "$app/Contents/MacOS/launch" "$@"; exit 0; fi
"$app/Contents/MacOS/launch" "$@" >/dev/null 2>&1 &
"#;

impl Fixture {
    // Apps on: a fake `open`, a fake Wine that records which loader ran Steam
    // and the game, and a fake `ps` that shows Steam once it has started.
    fn with_apps(label: &str) -> Self {
        let f = Self::new(label);
        let wine = r#"#!/bin/sh
case "$1" in
  *steam.exe)
    case " $* " in *" -applaunch "*)
      test -f "$CORKSCREW_ROOT/refuse" && exit 3
      sleep 2; printf '%s\n' "$*" > "$CORKSCREW_ROOT/asked"; exit 0 ;;
    esac
    printf '%s\n%s\n' "$0" "$*" > "$CORKSCREW_ROOT/steam-loader"
    printf 'Client version: 2\nSetLoginState: Success\n' >> "$(dirname "$1")/logs/steamui_login.txt"
    touch "$CORKSCREW_ROOT/running"
    ;;
  *) printf '%s\n%s\n%s\n' "$0" "$SteamAppId" "$1" > "$CORKSCREW_ROOT/last-game" ;;
esac
"#;
        fs::write(f.engine().join("bin/wine"), wine).unwrap();
        let ps = r#"#!/bin/sh
test -f "$CORKSCREW_ROOT/running" || exit 0
case "$*" in
  *-p*) echo 'corkscrew steam test --wait' ;;
  *) echo "59:00 $CORKSCREW_ROOT/bottles/test/drive_c/Program Files (x86)/Steam/steam.exe" ;;
esac
"#;
        for (tool, text) in [("ps", ps), ("open", OPEN)] {
            f.write(&format!("tools/{tool}"), text);
            fs::set_permissions(f.0.join("tools").join(tool), fs::Permissions::from_mode(0o755)).unwrap();
        }
        f.write(&format!("{STEAM}/logs/steamui_login.txt"), "Client version: 1\nSetLoginState: Success\n");
        f.write("bottles/test/drive_c/Game.exe", "");
        f
    }
    fn apps(&self, program: &Path) -> Command {
        let mut cmd = self.command(program);
        cmd.env("CORKSCREW_OPEN", self.0.join("tools/open"));
        cmd
    }
    fn cli(&self, args: &[&str]) -> Output {
        self.apps(Path::new(env!("CARGO_BIN_EXE_corkscrew"))).args(args).output().unwrap()
    }
    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.0.join(file)).unwrap_or_default()
    }
    // Steam "quits", so the host app's waiting process ends.
    fn quit_steam(&self) {
        let _ = fs::remove_file(self.0.join("running"));
        std::thread::sleep(std::time::Duration::from_millis(1500));
    }
}

// An icon opened with nothing running starts Steam inside Corkscrew.app
// (made for it), so a game later started from Steam's window is in the app
// too; the icon's own game runs from that app's loader.
#[test]
fn cold_icon_starts_steam_in_the_host_app() {
    let f = Fixture::with_apps("coldicon");
    f.write("bottles/test/corkscrew.conf", "engine=fixture\nexe.42=C:\\Game.exe\n");
    success(f.cli(&["shortcut", "test", "42"]));
    success(f.apps(&f.app().join("Contents/MacOS/launch")).output().unwrap());
    let host = "/Applications/Corkscrew.app/Contents/MacOS/wine\n";
    let steam = f.read("steam-loader");
    assert!(steam.contains(host) && steam.contains("-silent"), "{steam}");
    let game = f.read("last-game");
    assert!(game.contains(host) && game.contains("\n42\nC:\\Game.exe\n"), "{game}");
    f.quit_steam();
}

// The same for an icon of a game that Steam starts: Steam comes up in
// Corkscrew.app, then is asked for the game.
#[test]
fn cold_icon_without_exe_asks_the_hosted_steam() {
    let f = Fixture::with_apps("coldsteam");
    success(f.cli(&["shortcut", "test", "42"]));
    success(f.apps(&f.app().join("Contents/MacOS/launch")).output().unwrap());
    assert!(f.read("steam-loader").contains("/Applications/Corkscrew.app/Contents/MacOS/wine\n"), "{}", f.read("steam-loader"));
    assert!(f.read("asked").contains("-applaunch 42"), "{}", f.read("asked"));
    f.quit_steam();
}

// `launch` from a terminal goes through the game's icon, and still fails
// when the icon couldn't start the game, though `open -W` says all is well.
#[test]
fn cli_launch_reports_a_failure_inside_the_shortcut() {
    let f = Fixture::with_apps("clifail");
    f.write("bottles/test/corkscrew.conf", "engine=fixture\nexe.42=C:\\Missing.exe\n");
    let out = f.cli(&["launch", "test", "42"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("exe.42 isn't a program"), "{err}");
    assert!(!f.0.join("last-game").exists());

    f.write("bottles/test/corkscrew.conf", "engine=fixture\nexe.42=C:\\Game.exe\n");
    success(f.cli(&["launch", "test", "42"]));
    assert!(f.read("last-game").contains("\n42\nC:\\Game.exe\n"));
    f.quit_steam();
}

// Corkscrew.app taken by another bottle: say so, and start Steam as before.
#[test]
fn host_app_of_another_bottle_is_reported() {
    let f = Fixture::with_apps("collision");
    let host = "Applications/Corkscrew.app/Contents";
    f.write(&format!("{host}/Info.plist"), "<string>local.corkscrew.app</string>");
    f.write(&format!("{host}/Resources/corkscrew-launch"), "/nowhere/corkscrew\nsteam\nother\n--wait\n");
    f.write(&format!("{host}/MacOS/wine"), "");
    let out = f.cli(&["steam", "test"]);
    success(out.clone());
    assert!(String::from_utf8_lossy(&out.stderr).contains("another bottle"));
    for _ in 0..50 {
        if f.0.join("steam-loader").exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(f.read("steam-loader").starts_with(&f.engine().join("bin/wine").display().to_string()));
    f.quit_steam();
}

// An icon made before the launcher passed on `--status` (only the installed
// corkscrew was updated since): `launch` remakes it first, so a failure
// inside it still fails the command.
#[test]
fn cli_launch_updates_an_older_launcher_before_trusting_it() {
    let f = Fixture::with_apps("legacy");
    f.write("bottles/test/corkscrew.conf", "engine=fixture\nexe.42=C:\\Missing.exe\n");
    success(f.cli(&["shortcut", "test", "42"]));
    let resources = f.app().join("Contents/Resources");
    fs::remove_file(resources.join("corkscrew-launcher")).unwrap();
    let old = format!(
        "#!/bin/sh\nCORKSCREW_SHORTCUT=\"$(cd \"$(dirname \"$0\")/../..\" && pwd)\" exec '{}' launch test 42\n",
        env!("CARGO_BIN_EXE_corkscrew")
    );
    let launch = f.app().join("Contents/MacOS/launch");
    fs::remove_file(&launch).unwrap();
    fs::write(&launch, old).unwrap();
    fs::set_permissions(&launch, fs::Permissions::from_mode(0o755)).unwrap();
    let out = f.cli(&["launch", "test", "42"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("exe.42 isn't a program"));
    assert_eq!(fs::read_to_string(resources.join("corkscrew-launcher")).unwrap(), "2");
    f.quit_steam();
}

// A shortcut that never says how the launch went is a failure, not a success.
#[test]
fn cli_launch_needs_the_shortcut_to_answer() {
    let f = Fixture::with_apps("noanswer");
    f.write("bottles/test/corkscrew.conf", "engine=fixture\nexe.42=C:\\Game.exe\n");
    success(f.cli(&["shortcut", "test", "42"]));
    let out = f
        .command(Path::new(env!("CARGO_BIN_EXE_corkscrew")))
        .env("CORKSCREW_OPEN", "/usr/bin/true")
        .args(["launch", "test", "42"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("didn't say whether the game started"));
}

// A Steam-started icon with Steam already up waits until Steam has the
// request, and fails when Steam doesn't take it.
#[test]
fn warm_icon_waits_for_steam_to_take_the_request() {
    let f = Fixture::with_apps("warm");
    success(f.cli(&["shortcut", "test", "42"]));
    f.write("running", "");
    success(f.apps(&f.app().join("Contents/MacOS/launch")).output().unwrap());
    assert!(f.read("asked").contains("-applaunch 42"), "{}", f.read("asked"));
    f.write("refuse", "");
    let out = f.apps(&f.app().join("Contents/MacOS/launch")).output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("didn't take the request"));
    f.quit_steam();
}

fn other_bottles_host(dir: &Path) {
    let contents = dir.join("Corkscrew.app/Contents");
    for (file, text) in [
        ("Info.plist", "<string>local.corkscrew.app</string>"),
        ("Resources/corkscrew-launch", "/nowhere/corkscrew\nsteam\nother\n--wait\n"),
        ("Resources/corkscrew-launcher", "2"),
        ("MacOS/wine", ""),
    ] {
        fs::create_dir_all(contents.join(file).parent().unwrap()).unwrap();
        fs::write(contents.join(file), text).unwrap();
    }
}

// An outdated Corkscrew.app is updated where it is, whichever place that is,
// and another bottle's app in the other place is left alone.
#[test]
fn outdated_host_is_updated_in_its_own_place() {
    for system_is_ours in [false, true] {
        let f = Fixture::with_apps(if system_is_ours { "hostsys" } else { "hostuser" });
        let (system, user) = (f.0.join("SystemApps"), f.0.join("Applications"));
        fs::create_dir_all(&system).unwrap();
        let (ours, theirs) = if system_is_ours { (&system, &user) } else { (&user, &system) };
        let mut make = f.apps(Path::new(env!("CARGO_BIN_EXE_corkscrew")));
        if system_is_ours {
            make.env("CORKSCREW_SYSTEM_APPS", &system);
        }
        success(make.args(["app", "test"]).output().unwrap());
        let version = ours.join("Corkscrew.app/Contents/Resources/corkscrew-launcher");
        fs::remove_file(&version).unwrap();
        other_bottles_host(theirs);
        let out = f
            .apps(Path::new(env!("CARGO_BIN_EXE_corkscrew")))
            .env("CORKSCREW_SYSTEM_APPS", &system)
            .args(["steam", "test"])
            .output()
            .unwrap();
        success(out);
        assert_eq!(fs::read_to_string(&version).unwrap(), "2");
        let launch = fs::read_to_string(theirs.join("Corkscrew.app/Contents/Resources/corkscrew-launch")).unwrap();
        assert!(launch.contains("\nother\n"), "{launch}");
        let steam = f.read("steam-loader");
        assert!(steam.starts_with(&ours.join("Corkscrew.app/Contents/MacOS/wine").display().to_string()), "{steam}");
        f.quit_steam();
    }
}

// A first build whose Wine files can't all be put in the app leaves a plain
// shell-script app with nothing that passes for a native one, and both the
// terminal and the app itself then start the game directly.
#[test]
fn failed_native_build_leaves_a_plain_app_on_the_plain_path() {
    let f = Fixture::with_apps("partial");
    f.write("bottles/test/corkscrew.conf", "engine=fixture\nexe.42=C:\\Game.exe\n");
    fs::create_dir(f.engine().join("lib/wine/x86_64-unix/not-a-file.so")).unwrap();
    success(f.cli(&["shortcut", "test", "42"]));
    let contents = f.app().join("Contents");
    for gone in ["MacOS/wine", "MacOS/wineserver", "MacOS/launch.tmp", "lib", "bin", "share", "Resources/corkscrew-launch", "Resources/corkscrew-launcher", "Resources/corkscrew-engine"] {
        assert!(fs::symlink_metadata(contents.join(gone)).is_err(), "{gone} left behind");
    }
    assert!(fs::read_to_string(contents.join("MacOS/launch")).unwrap().starts_with("#!/bin/sh\n"));
    let engine = format!("{}\n42\nC:\\Game.exe\n", f.engine().join("bin/wine").display());
    success(f.cli(&["launch", "test", "42"]));
    assert_eq!(f.read("last-game"), engine);
    fs::remove_file(f.0.join("last-game")).unwrap();
    success(f.apps(&contents.join("MacOS/launch")).output().unwrap());
    assert_eq!(f.read("last-game"), engine);
    f.quit_steam();
}

// An icon that starts its game itself, with Steam already up: it says so when
// no live Corkscrew.app is known to host that Steam (started some other way,
// or the app died under it), and says nothing when one is.
#[test]
fn warm_icon_reports_steam_outside_the_host_app() {
    let f = Fixture::with_apps("warmout");
    f.write("bottles/test/corkscrew.conf", "engine=fixture\nexe.42=C:\\Game.exe\n");
    success(f.cli(&["shortcut", "test", "42"]));
    let icon = f.app().join("Contents/MacOS/launch");
    let note = "could not confirm a live host for Steam in 'test'";
    f.write("running", "");
    let out = f.apps(&icon).output().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains(note), "{}", String::from_utf8_lossy(&out.stderr));
    let game = f.read("last-game");
    assert!(game.contains("/Test Game.app/Contents/MacOS/wine\n42\nC:\\Game.exe\n"), "{game}");
    // A marker left by an app that died: its process isn't a waiting corkscrew.
    f.write("bottles/test/steam-app", &format!("{}\n1\n", f.0.join("Applications/Corkscrew.app").display()));
    f.write("tools/ps", "#!/bin/sh\ncase \"$*\" in *-p*) echo launchd ;; *) echo \"59:00 $CORKSCREW_ROOT/bottles/test/drive_c/Program Files (x86)/Steam/steam.exe\" ;; esac\n");
    fs::remove_file(f.0.join("last-game")).unwrap();
    let out = f.apps(&icon).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let game = f.read("last-game");
    assert!(game.contains("/Test Game.app/Contents/MacOS/wine\n42\nC:\\Game.exe\n"), "{game}");
    assert!(String::from_utf8_lossy(&out.stderr).contains(note), "{}", String::from_utf8_lossy(&out.stderr));
    fs::remove_file(f.0.join("running")).unwrap();
    fs::remove_file(f.0.join("bottles/test/steam-app")).unwrap();

    // Steam in the host app: nothing to report.
    let g = Fixture::with_apps("warmin");
    g.write("bottles/test/corkscrew.conf", "engine=fixture\nexe.42=C:\\Game.exe\n");
    success(g.cli(&["shortcut", "test", "42"]));
    let icon = g.app().join("Contents/MacOS/launch");
    success(g.apps(&icon).output().unwrap());
    let out = g.apps(&icon).output().unwrap();
    assert!(out.status.success());
    assert!(!String::from_utf8_lossy(&out.stderr).contains(note), "{}", String::from_utf8_lossy(&out.stderr));
    g.quit_steam();
}
