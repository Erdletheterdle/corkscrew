//! corkscrew: a small Wine bottle manager for Apple Silicon Macs.
//!
//! It drives a free Wine build (Sikarugir's) plus the helper libraries from
//! Sikarugir's Template. Everything lives under
//! `~/Library/Application Support/Corkscrew`:
//!   engines/<name>/wswine.bundle   the Wine build
//!   template-*/<x>.app/Contents    helper libraries and renderers
//!   bottles/<name>                 one Wine prefix per bottle, plus corkscrew.conf
//!   cache/SteamSetup.exe           the Windows Steam installer

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{exit, Command, Stdio};
mod bundle;
mod engine_stamp;
mod login;
use bundle::build_app;

// Wine 11.0_1 from the same project starts no Windows process on macOS 27
// (Sikarugir issue #295); 10.0_8 works.
const DEFAULT_ENGINE: &str = "sikarugir-10.0_8";
const STEAM_EXE: &str = "drive_c/Program Files (x86)/Steam/steam.exe";
/// Renderers, with the DLLs corkscrew 0.1 used to copy into the bottle.
const RENDERERS: &[(&str, &[&str])] = &[
    ("dxmt", &["d3d11.dll", "d3d10core.dll", "dxgi.dll"]),
    ("dxvk", &["d3d9.dll", "d3d10core.dll", "d3d11.dll", "dxgi.dll"]),
    // Apple's D3DMetal (Game Porting Toolkit): DirectX 11 and 12. Corkscrew
    // uses the copy in the helper bundle and never ships it. Apple's licence
    // covers evaluating games on Apple hardware and non-commercial distribution.
    ("d3dmetal", &[]),
];
const BAK: &str = "corkscrew-bak";

type Res<T> = Result<T, String>;

fn root() -> PathBuf {
    if let Ok(r) = std::env::var("CORKSCREW_ROOT") {
        return PathBuf::from(r);
    }
    let home = std::env::var("HOME").expect("HOME is not set");
    Path::new(&home).join("Library/Application Support/Corkscrew")
}

/// `<root>/template-*/<x>.app/Contents`: the newest one by name.
fn template_contents() -> Res<PathBuf> {
    let mut found: Vec<PathBuf> = Vec::new();
    for t in read_dir(&root())? {
        if !file_name(&t).starts_with("template-") {
            continue;
        }
        for app in read_dir(&t)? {
            let c = app.join("Contents");
            if c.join("Frameworks").is_dir() {
                found.push(c);
            }
        }
    }
    found.sort();
    found.pop().ok_or_else(|| "no helper libraries found (template-* folder missing)".to_string())
}

fn read_dir(p: &Path) -> Res<Vec<PathBuf>> {
    let rd = fs::read_dir(p).map_err(|e| format!("can't read {}: {e}", p.display()))?;
    Ok(rd.filter_map(|e| e.ok().map(|e| e.path())).collect())
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

// ---- bottles ---------------------------------------------------------------

struct Bottle {
    name: String,
    dir: PathBuf,
    conf: BTreeMap<String, String>,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

impl Bottle {
    fn path(name: &str) -> Res<PathBuf> {
        if !valid_name(name) {
            return Err(format!("bad bottle name '{name}' (letters, digits, - _ . only)"));
        }
        Ok(root().join("bottles").join(name))
    }

    fn open(name: &str) -> Res<Bottle> {
        let dir = Bottle::path(name)?;
        if !dir.join("system.reg").is_file() {
            return Err(format!("no bottle named '{name}' (try: corkscrew create {name})"));
        }
        let conf = parse_conf(&fs::read_to_string(dir.join("corkscrew.conf")).unwrap_or_default());
        Ok(Bottle { name: name.to_string(), dir, conf })
    }

    fn get(&self, key: &str, default: &str) -> String {
        self.conf.get(key).cloned().unwrap_or_else(|| default.to_string())
    }

    fn save(&self) -> Res<()> {
        let text: String = self.conf.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
        fs::write(self.dir.join("corkscrew.conf"), text).map_err(|e| e.to_string())
    }

    fn engine(&self) -> PathBuf {
        root().join("engines").join(self.get("engine", DEFAULT_ENGINE)).join("wswine.bundle")
    }
}

fn parse_conf(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect()
}

/// `game.APPID.KEY` split into (APPID, KEY).
fn game_key(k: &str) -> Option<(&str, &str)> {
    let (id, rest) = k.strip_prefix("game.")?.split_once('.')?;
    valid_appid(id).then_some((id, rest))
}

/// A bottle's settings with one game's `game.APPID.*` settings laid over them.
fn game_conf(conf: &BTreeMap<String, String>, appid: &str) -> BTreeMap<String, String> {
    let mut out = conf.clone();
    for (k, v) in conf {
        if let Some((_, rest)) = game_key(k).filter(|(id, _)| *id == appid) {
            out.insert(rest.to_string(), v.clone());
        }
    }
    out
}

// ---- running Wine ----------------------------------------------------------

/// The environment for one bottle, as (name, value) pairs.
fn wine_env(prefix: &Path, conf: &BTreeMap<String, String>, contents: &Path) -> Vec<(String, String)> {
    let get = |k: &str, d: &str| conf.get(k).cloned().unwrap_or_else(|| d.to_string());
    let fw = contents.join("Frameworks");
    let renderer = get("renderer", "wined3d");
    let renderer_dir = contents.join("SharedSupport/renderer").join(&renderer);
    let mut lib_path = format!("{}:/usr/lib", fw.display());
    if renderer == "d3dmetal" {
        lib_path = format!("{}:{lib_path}", renderer_dir.join("external").display());
    }
    let mut env = vec![
        ("WINEPREFIX".to_string(), prefix.display().to_string()),
        ("DYLD_FALLBACK_LIBRARY_PATH".to_string(), lib_path),
        ("WINEDEBUG".to_string(), std::env::var("WINEDEBUG").unwrap_or_else(|_| "-all".into())),
    ];
    // MoltenVK prints its whole feature list on every start unless told not to.
    env.push(("MVK_CONFIG_LOG_LEVEL".to_string(), "1".to_string()));
    let icd = contents.join("Resources/vulkan/icd.d/MoltenVK_icd.json");
    if icd.is_file() {
        env.push(("VK_ICD_FILENAMES".to_string(), icd.display().to_string()));
    }
    if get("msync", "on") == "on" {
        env.push(("WINEMSYNC".to_string(), "1".to_string()));
    }
    // Sikarugir's Wine loads a renderer when its own variable points at the
    // renderer's `wine` folder. Plain WINEDLLPATH + WINEDLLOVERRIDES does not
    // work with this build: it keeps loading Wine's built-in d3d11.
    if RENDERERS.iter().any(|(n, _)| *n == renderer) {
        let wine_dir = renderer_dir.join("wine");
        env.push((format!("WINEDLLPATH_{}", renderer.to_uppercase()), wine_dir.display().to_string()));
    }
    if renderer == "d3dmetal" {
        let ext = renderer_dir.join("external");
        env.push(("CX_APPLEGPTK_LIBD3DSHARED_PATH".to_string(), ext.join("libd3dshared.dylib").display().to_string()));
        env.push(("DYLD_FALLBACK_FRAMEWORK_PATH".to_string(), ext.display().to_string()));
    }
    for (k, v) in conf {
        if let Some(name) = k.strip_prefix("env.") {
            env.push((name.to_string(), v.clone()));
        }
    }
    env
}

fn wine_cmd(engine: &Path, prefix: &Path, conf: &BTreeMap<String, String>, tool: &str) -> Res<Command> {
    wine_cmd_at(engine.join("bin").join(tool), prefix, conf)
}

/// A Wine command that runs the loader at `exe`: the engine's own, or a
/// shortcut's copy of it.
fn wine_cmd_at(exe: PathBuf, prefix: &Path, conf: &BTreeMap<String, String>) -> Res<Command> {
    if !exe.is_file() {
        return Err(format!("Wine build missing: {}", exe.display()));
    }
    let mut c = Command::new(exe);
    c.envs(wine_env(prefix, conf, &template_contents()?));    Ok(c)
}

fn run_wait(mut c: Command) -> Res<i32> {
    let st = c.stdin(Stdio::null()).status().map_err(|e| format!("couldn't start Wine: {e}"))?;
    Ok(st.code().unwrap_or(1))
}

// ---- renderers -------------------------------------------------------------

/// Check the renderer exists, and undo the DLL swap that corkscrew 0.1 did
/// (it copied renderer DLLs into the bottle and kept Wine's as backups).
fn apply_renderer(b: &Bottle, renderer: &str) -> Res<()> {
    for sysdir in ["system32", "syswow64"] {
        let sys = b.dir.join("drive_c/windows").join(sysdir);
        for dll in RENDERERS.iter().flat_map(|(_, d)| d.iter()) {
            let bak = sys.join(format!("{dll}.{BAK}"));
            if bak.is_file() {
                fs::rename(&bak, sys.join(dll)).map_err(|e| e.to_string())?;
            }
        }
    }
    if renderer != "wined3d" {
        let dir = template_contents()?.join("SharedSupport/renderer").join(renderer).join("wine/x86_64-windows");
        if !dir.is_dir() {
            return Err(format!("renderer '{renderer}' isn't in the helper bundle"));
        }
    }
    Ok(())
}

// ---- commands --------------------------------------------------------------

fn cmd_doctor() -> Res<i32> {
    let mut bad = 0;
    let mut check = |ok: bool, what: &str| {
        println!("{} {what}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            bad += 1;
        }
    };
    check(cfg!(target_os = "macos"), "running on macOS");
    check(Path::new("/Library/Apple/usr/share/rosetta").exists(), "Rosetta installed");
    let engine = root().join("engines").join(DEFAULT_ENGINE).join("wswine.bundle/bin/wine");
    check(engine.is_file(), &format!("Wine build {DEFAULT_ENGINE}"));
    match template_contents() {
        Ok(c) => {
            check(c.join("Frameworks/libinotify.0.dylib").is_file(), "helper libraries");
            for (r, _) in RENDERERS {
                check(c.join("SharedSupport/renderer").join(r).join("wine").is_dir(), &format!("renderer {r}"));
            }
        }
        Err(e) => check(false, &e),
    }
    check(root().join("cache/SteamSetup.exe").is_file(), "Steam installer in cache");
    Ok(if bad == 0 { 0 } else { 1 })
}

fn cmd_create(name: &str) -> Res<i32> {
    let dir = Bottle::path(name)?;
    if dir.join("system.reg").is_file() {
        return Err(format!("bottle '{name}' already exists"));
    }
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let engine = root().join("engines").join(DEFAULT_ENGINE).join("wswine.bundle");
    let conf = BTreeMap::new();
    let mut c = wine_cmd(&engine, &dir, &conf, "wine")?;
    // No Mono/Gecko install prompts while the bottle is being made.
    c.env("WINEDLLOVERRIDES", "mscoree,mshtml=");
    c.args(["wineboot", "--init"]);
    println!("creating bottle '{name}' (about a minute)...");
    let code = run_wait(c)?;
    let mut s = wine_cmd(&engine, &dir, &conf, "wineserver")?;
    s.arg("-w");
    run_wait(s)?;
    if code != 0 || !dir.join("system.reg").is_file() {
        return Err(format!("Wine didn't finish setting up '{name}' (exit {code})"));
    }
    let b = Bottle { name: name.to_string(), dir, conf: BTreeMap::from([
        ("engine".to_string(), DEFAULT_ENGINE.to_string()),
        // Wine's built-in d3d11 can't start most games here. D3DMetal covers
        // DirectX 11 and 12; DXMT is the open-source DirectX 11 alternative.
        ("renderer".to_string(), "d3dmetal".to_string()),
    ]) };
    b.save()?;
    println!("created {}", b.dir.display());
    Ok(0)
}

fn cmd_list() -> Res<i32> {
    let dir = root().join("bottles");
    let mut names: Vec<String> = read_dir(&dir).unwrap_or_default().iter().map(|p| file_name(p)).collect();
    names.sort();
    for n in names {
        if let Ok(b) = Bottle::open(&n) {
            let steam = if b.dir.join(STEAM_EXE).is_file() { "  steam" } else { "" };
            println!("{:<16} renderer={}  msync={}{steam}", b.name, b.get("renderer", "wined3d"), b.get("msync", "on"));
        }
    }
    Ok(0)
}

fn cmd_run(name: &str, args: &[String]) -> Res<i32> {
    let b = Bottle::open(name)?;
    if args.is_empty() {
        return Err("run needs a program, e.g. corkscrew run games notepad".into());
    }
    let mut c = wine_cmd(&b.engine(), &b.dir, &b.conf, "wine")?;
    c.args(args);
    run_wait(c)
}

fn cmd_set(name: &str, key: &str, value: &str) -> Res<i32> {
    let mut b = Bottle::open(name)?;
    // `game.APPID.KEY` sets KEY for one game only.
    let (game, setting) = match game_key(key) {
        Some((id, rest)) => (Some(id), rest),
        None => (None, key),
    };
    match setting {
        "renderer" => {
            let known = value == "wined3d" || RENDERERS.iter().any(|(n, _)| *n == value);
            if !known {
                return Err("renderer must be wined3d, dxmt, dxvk or d3dmetal".into());
            }
            apply_renderer(&b, value)?;
        }
        k if k.starts_with("env.") && k.len() > 4 => {}
        // Everything in a bottle shares one Wine server, so the Wine build and
        // msync can't differ per game.
        _ if game.is_some() => return Err("per-game settings: game.APPID.renderer, game.APPID.env.NAME".into()),
        "msync" if value == "on" || value == "off" => {}
        "msync" => return Err("msync must be on or off".into()),
        "engine" => {
            if !root().join("engines").join(value).join("wswine.bundle/bin/wine").is_file() {
                return Err(format!("no Wine build named '{value}'"));
            }
        }
        "steam_args" => {}
        k if k.strip_prefix("exe.").is_some_and(valid_appid) => {
            let unix = win_to_unix(&b.dir, value).ok_or("the program must be a path on the bottle's C: drive, e.g. C:\\Games\\x.exe")?;
            if !unix.is_file() {
                return Err(format!("no such program in '{name}': {value}"));
            }
        }
        k if k.strip_prefix("args.").is_some_and(valid_appid) => {}
        _ => return Err("settings: renderer, msync, engine, steam_args, env.NAME, exe.APPID, args.APPID, game.APPID.renderer, game.APPID.env.NAME".into()),
    }
    b.conf.insert(key.to_string(), value.to_string());
    b.save()?;
    println!("{name}: {key}={value}");
    if let Some(id) = game.filter(|id| !b.conf.contains_key(&format!("exe.{id}"))) {
        println!("note: this applies once exe.{id} is set. A game that Steam starts gets Steam's settings, not its own.");
    }
    Ok(0)
}

fn cmd_unset(name: &str, key: &str) -> Res<i32> {
    let mut b = Bottle::open(name)?;
    if b.conf.remove(key).is_none() {
        return Err(format!("'{name}' has no setting '{key}'"));
    }
    b.save()?;
    println!("{name}: removed {key}");
    Ok(0)
}

fn cmd_steam(name: &str, install: bool) -> Res<i32> {
    let b = Bottle::open(name)?;
    let steam = b.dir.join(STEAM_EXE);
    if install {
        if steam.is_file() {
            println!("Steam is already in '{name}'");
            return Ok(0);
        }
        let setup = root().join("cache/SteamSetup.exe");
        if !setup.is_file() {
            return Err(format!("missing {}", setup.display()));
        }
        let mut c = wine_cmd(&b.engine(), &b.dir, &b.conf, "wine")?;
        c.arg(&setup).arg("/S");
        println!("installing Steam into '{name}'...");
        run_wait(c)?;
        let mut s = wine_cmd(&b.engine(), &b.dir, &b.conf, "wineserver")?;
        s.arg("-w");
        run_wait(s)?;
        if !steam.is_file() {
            return Err("the Steam installer ran but steam.exe isn't there".into());
        }
        println!("Steam installed. Start it with: corkscrew steam {name}");
        // Steam is opened through this app, so macOS can turn Game Mode on.
        host_app(&b);
        return Ok(0);
    }
    if !steam.is_file() {
        return Err(format!("Steam isn't in '{name}' (try: corkscrew steam {name} --install)"));
    }
    if start_steam_hosted(&b, false) {
        // It was opened behind other windows; a bare `steam` wants it in front.
        if let (Some(open), Some(app)) = (opener(), host_app(&b)) {
            let _ = Command::new(open).arg(&app).status();
        }
    } else {
        start_steam(&b, &[])?;
    }
    println!("Steam is starting in '{name}' (log: {})", b.dir.join("corkscrew.log").display());
    Ok(0)
}

/// Whether an app's launch file (this program's path, then its arguments)
/// has exactly these arguments.
fn launches(launch_file: &str, args: &[&str]) -> bool {
    launch_file.lines().skip(1).eq(args.iter().copied())
}

/// Which of the Corkscrew.app places holds this bottle's app. `Err(true)`
/// when a place is taken by something else (another bottle's app), so none
/// can be made; `Err(false)` when they're all free. Each place is: whether
/// anything is there, its launch file's text, and whether it has a Wine loader.
fn pick_host(places: &[(bool, String, bool)], bottle: &str) -> Result<usize, bool> {
    places.iter().position(|(_, launch, wine)| *wine && launches(launch, &["steam", bottle, "--wait"])).ok_or(places.iter().any(|(there, ..)| *there))
}

/// The program that opens an app: macOS's `open`. Under a custom
/// `CORKSCREW_ROOT` (a test setup) there is none, so corkscrew's apps are
/// neither looked for nor made: an app opened by macOS wouldn't know about
/// that root. A test names a stand-in with `CORKSCREW_OPEN`.
fn opener() -> Option<PathBuf> {
    // Run by a shell-script app (see `write_app`): start things directly.
    if std::env::var_os("CORKSCREW_PLAIN").is_some() {
        return None;
    }
    match std::env::var_os("CORKSCREW_OPEN") {
        Some(p) => Some(p.into()),
        None if std::env::var_os("CORKSCREW_ROOT").is_some() => None,
        None => Some("/usr/bin/open".into()),
    }
}

/// Where Corkscrew.app can be: `/Applications` (not under a custom root, which
/// keeps to its own `HOME`), then `~/Applications`.
fn host_places() -> Vec<PathBuf> {
    let mut places = Vec::new();
    // A test names a stand-in for /Applications.
    if let Some(system) = std::env::var_os("CORKSCREW_SYSTEM_APPS") {
        places.push(Path::new(&system).join("Corkscrew.app"));
    } else if std::env::var_os("CORKSCREW_ROOT").is_none() {
        places.push(PathBuf::from("/Applications/Corkscrew.app"));
    }
    places.extend(std::env::var("HOME").ok().map(|home| Path::new(&home).join("Applications/Corkscrew.app")));
    places
}

/// Tell the user why Game Mode won't apply. A shortcut has no terminal, so
/// there it is also a notification.
fn note(msg: &str) {
    eprintln!("note: {msg}");
    if std::env::var_os(SHORTCUT_ENV).is_some() && std::env::var_os("CORKSCREW_ROOT").is_none() {
        let script = format!("display notification \"{}\" with title \"Corkscrew\"", msg.replace(['"', '\\'], "'"));
        let _ = Command::new("/usr/bin/osascript").args(["-e", &script]).output();
    }
}

/// The Corkscrew.app that starts Steam in this bottle, made when there is no
/// Corkscrew.app at all. Says so when the one there is another bottle's.
fn host_app(b: &Bottle) -> Option<PathBuf> {
    opener()?;
    let places = host_places();
    let look = |app: &PathBuf| (app.exists(), fs::read_to_string(app.join("Contents/Resources").join(SHORTCUT_FILE)).unwrap_or_default(), app.join("Contents/MacOS/wine").is_file());
    match pick_host(&places.iter().map(look).collect::<Vec<_>>(), &b.name) {
        Ok(i) if launcher_current(&places[i]) => Some(places[i].clone()),
        // Its launcher is from an older corkscrew: remake it in place.
        Ok(i) => make_app_at(b, &places[i]).inspect_err(|e| note(&format!("couldn't update {}, so no Game Mode: {e}", places[i].display()))).ok().filter(|_| look(&places[i]).2 && launcher_current(&places[i])).map(|_| places[i].clone()),
        Err(true) => {
            note(&format!("Corkscrew.app starts Steam in another bottle, so Steam in '{0}' runs outside it and its games get no Game Mode (to use it for this bottle: corkscrew app {0})", b.name));
            None
        }
        Err(false) => make_app(b).inspect_err(|e| note(&format!("couldn't make Corkscrew.app, so no Game Mode: {e}"))).ok().filter(|app| look(app).2 && launcher_current(app)),
    }
}

/// Says so when Steam is running and no live Corkscrew.app is known to have
/// started it: started some other way, or left behind by an app that died.
/// Which loader that Steam uses isn't known then, so nothing is claimed
/// about it.
fn note_unhosted(b: &Bottle) {
    if steam_app_loader(b).is_none() && opener().is_some() {
        note(&format!("Corkscrew could not confirm a live host for Steam in '{}'. For Game Mode when using the Play button, quit Steam and reopen Corkscrew.app", b.name));
    }
}

/// Start Steam through the bottle's Corkscrew.app, so macOS counts Steam and
/// every game it starts as that app and can turn Game Mode on. `silent` keeps
/// Steam's window away. False when Steam is already running or there is no
/// such app (the reason is told): the caller then starts Steam as before.
fn start_steam_hosted(b: &Bottle, silent: bool) -> bool {
    if steam_running(b) {
        note_unhosted(b);
        return false;
    }
    let (Some(app), Some(open)) = (host_app(b), opener()) else { return false };
    // -g: behind what's in front, which may be the game about to start.
    let mut open = Command::new(open);
    open.arg("-g").arg(&app);
    if silent {
        open.args(["--args", "-silent"]);
    }
    if !open.status().is_ok_and(|s| s.success()) {
        return false;
    }
    for _ in 0..60 {
        if steam_app_loader(b).is_some() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    steam_running(b)
}

/// What Corkscrew.app runs: start Steam from the app's own copy of the Wine
/// loader, so macOS counts Steam and the games it starts as that app, and
/// stay until Steam quits, because macOS stops everything an app started
/// once the app's own process ends.
fn cmd_steam_wait(name: &str, extra: &[String]) -> Res<i32> {
    let b = Bottle::open(name)?;
    check_running_host(&b)?;
    refresh_own_shortcut(&b, &["steam", name, "--wait"])?;
    // Steam already running was started some other way, not from this app.
    let ours = !steam_running(&b) && own_loader().is_some();
    start_steam_from(&b, extra, own_loader().unwrap_or_else(|| b.engine().join("bin/wine"))).map(drop)?;
    let marker = b.dir.join(STEAM_APP_FILE);
    let mine = format!("{}\n{}\n", std::env::var(SHORTCUT_ENV).unwrap_or_default(), std::process::id());
    if ours {
        let _ = fs::write(&marker, &mine);
    }
    let second = std::time::Duration::from_secs(1);
    for _ in 0..60 {
        if steam_running(&b) {
            break;
        }
        std::thread::sleep(second);
    }
    while steam_running(&b) {
        std::thread::sleep(second);
    }
    // Not one a later Corkscrew.app wrote.
    if fs::read_to_string(&marker).is_ok_and(|m| m == mine) {
        let _ = fs::remove_file(&marker);
    }
    Ok(0)
}

/// The Wine loader of the Corkscrew.app that has Steam running in the bottle,
/// if one does. The marker names the app and its waiting process; a marker
/// left by one that died doesn't count.
fn steam_app_loader(b: &Bottle) -> Option<PathBuf> {
    let marker = fs::read_to_string(b.dir.join(STEAM_APP_FILE)).ok()?;
    let (app, pid) = marker.trim_end().split_once('\n')?;
    pid.parse::<u32>().ok()?;
    let out = Command::new("ps").args(["-p", pid, "-o", "command="]).output().ok()?;
    if !String::from_utf8_lossy(&out.stdout).contains("--wait") || !steam_running(b) {
        return None;
    }
    Some(Path::new(app).join("Contents/MacOS/wine")).filter(|p| p.is_file())
}

// A running Steam may start another game at any time. Keep its loader and
// libraries together until it quits, including when launched from the CLI.
fn check_running_host(b: &Bottle) -> Res<()> {
    if let Some(loader) = steam_app_loader(b) {
        let app = loader.ancestors().nth(3).ok_or("invalid Steam host path")?;
        if fs::read_to_string(app.join(STAMP)).ok() != Some(engine_stamp::snapshot(&b.engine())?) {
            if std::env::var_os(SHORTCUT_ENV).is_some() {
                let _ = Command::new("/usr/bin/osascript")
                    .args(["-e", r#"display notification "Quit Steam and reopen Corkscrew.app to refresh Wine." with title "Corkscrew""#])
                    .output();
            }
            return Err(format!("quit Steam in '{}' and reopen {} to refresh Wine before launching a game", b.name, app.display()));
        }
    }
    Ok(())
}

/// Start steam.exe in the bottle with extra arguments. If Steam is already
/// running there, it hands the arguments to the running copy.
fn start_steam(b: &Bottle, extra: &[String]) -> Res<()> {
    start_steam_from(b, extra, b.engine().join("bin/wine")).map(drop)
}

/// `start_steam` with the Wine loader to run it from.
fn start_steam_from(b: &Bottle, extra: &[String], loader: PathBuf) -> Res<std::process::Child> {
    let steam = b.dir.join(STEAM_EXE);
    if !steam.is_file() {
        return Err(format!("Steam isn't in '{}' (try: corkscrew steam {} --install)", b.name, b.name));
    }
    let log = fs::OpenOptions::new().create(true).append(true).open(b.dir.join("corkscrew.log")).map_err(|e| e.to_string())?;
    let mut c = wine_cmd_at(loader, &b.dir, &b.conf)?;
    c.env_remove(SHORTCUT_ENV);
    c.arg(&steam).args(b.get("steam_args", "").split_whitespace()).args(extra);
    c.stdin(Stdio::null()).stdout(log.try_clone().map_err(|e| e.to_string())?).stderr(log);
    c.spawn().map_err(|e| format!("couldn't start Steam: {e}"))
}

/// The value of `"key"  "value"` in a Steam .acf file.
fn acf_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let mut parts = l.trim().split('"');
        (parts.nth(1)? == key).then(|| parts.nth(1).map(str::to_string))?
    })
}

/// Installed games in a bottle as (app id, name), sorted by name.
fn installed_games(b: &Bottle) -> Vec<(String, String)> {
    let dir = b.dir.join(STEAM_EXE).with_file_name("steamapps");
    let mut games: Vec<(String, String)> = read_dir(&dir)
        .unwrap_or_default()
        .iter()
        .filter(|p| file_name(p).starts_with("appmanifest_") && file_name(p).ends_with(".acf"))
        .filter_map(|p| {
            let text = fs::read_to_string(p).ok()?;
            Some((acf_value(&text, "appid")?, acf_value(&text, "name")?))
        })
        .filter(|(_, name)| name != "Steamworks Common Redistributables")
        .collect();
    games.sort_by(|a, b| a.1.cmp(&b.1));
    games
}

fn valid_appid(id: &str) -> bool {
    !id.is_empty() && id.len() <= 10 && id.chars().all(|c| c.is_ascii_digit())
}

fn cmd_games(name: &str) -> Res<i32> {
    let b = Bottle::open(name)?;
    for (id, game) in installed_games(&b) {
        println!("{id:<10} {game}");
    }
    Ok(0)
}

/// The file in the bottle that a `C:\...` Windows path names.
fn win_to_unix(bottle: &Path, win: &str) -> Option<PathBuf> {
    let rest = win.strip_prefix("C:\\").or_else(|| win.strip_prefix("c:\\"))?;
    if rest.is_empty() || rest.split('\\').any(|part| part.is_empty() || part == "..") {
        return None;
    }
    Some(rest.split('\\').fold(bottle.join("drive_c"), |p, part| p.join(part)))
}

fn steam_running(b: &Bottle) -> bool {
    let steam = b.dir.join(STEAM_EXE).display().to_string();
    // Not pgrep: the path has "(x86)" in it, which pgrep reads as a pattern.
    Command::new("ps").args(["ax", "-o", "command="]).output().is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(&steam))
}

/// How many seconds the bottle's newest steam.exe has been running.
fn steam_age(b: &Bottle) -> Option<u64> {
    let steam = b.dir.join(STEAM_EXE).display().to_string();
    let out = Command::new("ps").args(["ax", "-o", "etime=,command="]).output().ok()?;
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.contains(&steam)).filter_map(|l| etime_secs(l.split_whitespace().next()?)).min()
}

/// Seconds from ps's elapsed time, `[[DD-]HH:]MM:SS`.
fn etime_secs(t: &str) -> Option<u64> {
    let (days, rest) = t.split_once('-').map_or(Some((0, t)), |(d, r)| Some((d.parse::<u64>().ok()?, r)))?;
    rest.split(':').try_fold(0, |s, p| Some(s * 60 + p.parse::<u64>().ok()?)).map(|s| s + days * 86400)
}

/// Whether Steam's login log shows its latest start as signed in.
fn steam_signed_in(log: &str) -> bool {
    let session = log.rfind("Client version:").map_or(log, |i| &log[i..]);
    session.contains("SetLoginState: Success")
}

/// Start a game's own program instead of asking Steam to start it. Some games'
/// launcher programs fail under Wine (a runtime check, a web launcher) while
/// the game itself runs. Steam has to be up first so the game finds its owner.
fn launch_direct(b: &Bottle, appid: &str, win_exe: &str) -> Res<()> {
    let exe = win_to_unix(&b.dir, win_exe).filter(|p| p.is_file()).ok_or(format!("exe.{appid} isn't a program in '{}': {win_exe}", b.name))?;
    // Steam needs to be signed in before a game can ask it who owns it; a game
    // started sooner sits on its loading screen. Steam's login log says when.
    let login = b.dir.join(STEAM_EXE).with_file_name("logs/steamui_login.txt");
    let mut previous = None;
    if !steam_running(b) {
        previous = fs::metadata(&login).ok();
        // In Corkscrew.app, so a game started later from Steam's own window
        // gets Game Mode too.
        if !start_steam_hosted(b, true) {
            start_steam(b, &["-silent".to_string()])?;
        }
    } else {
        // This game runs from the shortcut's loader either way. Whether one
        // started later from Steam's own window gets Game Mode can't be told
        // without a live host, so say how to be sure.
        note_unhosted(b);
    }
    let log = fs::OpenOptions::new().create(true).append(true).open(b.dir.join("corkscrew.log")).map_err(|e| e.to_string())?;
    login::wait(b, &login, previous.as_ref(), &log)?;
    // Started from a shortcut, run the shortcut's own copy of the Wine loader:
    // macOS only counts the game as that app (Game Mode needs it) when the
    // running program is inside the app.
    // While Corkscrew.app has Steam running, macOS turns Game Mode off for a
    // game run from a shortcut's loader but on for one run from the app's, so
    // use the app's then.
    let mut c = wine_cmd_at(steam_app_loader(b).or_else(own_loader).unwrap_or_else(|| b.engine().join("bin/wine")), &b.dir, &game_conf(&b.conf, appid))?;
    c.env_remove(SHORTCUT_ENV);
    // The Windows path, not the Mac one: given the Mac path Wine runs the game
    // from its Z: drive, and Unreal games then exit at once.
    c.arg(win_exe).args(b.get(&format!("args.{appid}"), "").split_whitespace());
    c.env("SteamAppId", appid).env("SteamGameId", appid);
    if let Some(dir) = exe.parent() {
        c.current_dir(dir);
    }
    c.stdin(Stdio::null()).stdout(log.try_clone().map_err(|e| e.to_string())?).stderr(log);
    // Become the game instead of starting it as a child. macOS ends everything
    // a shortcut started once the shortcut's own process exits, and it only
    // treats the game as the shortcut's app (Game Mode needs that) when the
    // game is that very process.
    use std::os::unix::process::CommandExt;
    report(&Ok(0));
    let e = c.exec();
    Err(format!("couldn't start {win_exe}: {e}"))
}

fn cmd_launch(name: &str, appid: &str) -> Res<i32> {
    if !valid_appid(appid) {
        return Err(format!("'{appid}' isn't a Steam app id (see: corkscrew games {name})"));
    }
    let b = Bottle::open(name)?;
    check_running_host(&b)?;
    refresh_own_shortcut(&b, &["launch", name, appid])?;
    if let Some(exe) = b.conf.get(&format!("exe.{appid}")) {
        // From a terminal, open the game's icon (made if it has none): macOS
        // then counts the game as that app and can turn Game Mode on.
        if std::env::var_os(SHORTCUT_ENV).is_none() {
            if let Some(app) = game_app(&b, appid) {
                println!("launching app {appid} in '{name}' through {} (this waits until the game closes)", app.display());
                // -W: until the app's process, which becomes the game, ends.
                // `open` doesn't pass on how that went, so the shortcut
                // writes what stopped it from starting the game to a file.
                let status = b.dir.join(format!("launch-status-{}", std::process::id()));
                let _ = fs::remove_file(&status);
                let opened = Command::new(opener().ok_or("no way to open apps")?).arg("-W").arg(&app).arg("--args").arg("--status").arg(&status).status();
                // Once the game has started, how it ends isn't known here: the
                // shortcut's process becomes Wine, and `open` hides its exit code.
                let failed = fs::read_to_string(&status);
                let _ = fs::remove_file(&status);
                return match (opened, failed.as_deref()) {
                    (Ok(st), Ok("ok")) if st.success() => Ok(0),
                    (Ok(st), Err(_)) if st.success() => Err(format!("{} didn't say whether the game started (if the game was already open, close it first)", app.display())),
                    (_, Ok(why)) if why != "ok" => Err(why.to_string()),
                    _ => Err(format!("couldn't open {}", app.display())),
                };
            }
        }
        println!("launching app {appid} in '{name}' from {exe} (this waits until the game closes)");
        launch_direct(&b, appid, exe)?;
        return Ok(0);
    }
    if b.conf.keys().any(|k| game_key(k).is_some_and(|(id, _)| id == appid)) {
        eprintln!("note: the game.{appid}.* settings are not used, because Steam starts this game. Set exe.{appid} to use them.");
    }
    // Bring Steam up inside Corkscrew.app first, then hand the request to
    // that Steam.
    let login = b.dir.join(STEAM_EXE).with_file_name("logs/steamui_login.txt");
    let previous = fs::metadata(&login).ok();
    let was_running = steam_running(&b);
    let hosted = start_steam_hosted(&b, false);
    if hosted {
        let log = fs::OpenOptions::new().create(true).append(true).open(b.dir.join("corkscrew.log")).map_err(|e| e.to_string())?;
        login::wait(&b, &login, previous.as_ref(), &log)?;
    }
    let mut ask = start_steam_from(&b, &["-applaunch".to_string(), appid.to_string()], b.engine().join("bin/wine"))?;
    if hosted || was_running {
        // This steam.exe only hands the request to the Steam that's running.
        // Let it finish: macOS ends what a shortcut started once the
        // shortcut's own process exits.
        if !ask.wait().is_ok_and(|s| s.success()) {
            return Err(format!("Steam in '{name}' didn't take the request to start app {appid}"));
        }
    }
    println!("launching app {appid} in '{name}'");
    Ok(0)
}

/// The game's shortcut app, made when it has none. Says so when another app
/// has its name.
fn game_app(b: &Bottle, appid: &str) -> Option<PathBuf> {
    opener()?;
    let (_, game) = installed_games(b).into_iter().find(|(id, _)| id == appid)?;
    let app = Path::new(&std::env::var("HOME").ok()?).join("Applications").join(format!("{}.app", app_file_name(&game)));
    let ours = || launches(&fs::read_to_string(app.join("Contents/Resources").join(SHORTCUT_FILE)).unwrap_or_default(), &["launch", &b.name, appid]) && app.join("Contents/MacOS/wine").is_file();
    if ours() && launcher_current(&app) {
        return Some(app);
    }
    // Ours with an older launcher is remade below.
    if app.exists() && !ours() {
        note(&format!("{} isn't this game's corkscrew shortcut, so the game runs without Game Mode (remake it: corkscrew shortcut {} {appid})", app.display(), b.name));
        return None;
    }
    cmd_shortcut(&b.name, appid).inspect_err(|e| note(&format!("couldn't make the game's shortcut, so no Game Mode: {e}"))).ok()?;
    (ours() && launcher_current(&app)).then_some(app)
}

/// A file-name-safe version of a game's name.
fn app_file_name(game: &str) -> String {
    let clean: String = game.chars().map(|c| if c.is_alphanumeric() || " -_.,'&!".contains(c) { c } else { ' ' }).collect();
    let clean = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    let clean = clean.trim_matches(|c| c == '.' || c == ' ').to_string();
    if clean.is_empty() { "Game".to_string() } else { clean }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Make `~/Applications/<Game>.app`, a double-clickable launcher for one game.
fn cmd_shortcut(name: &str, appid: &str) -> Res<i32> {
    let b = Bottle::open(name)?;
    let games = installed_games(&b);
    let Some((_, game)) = games.iter().find(|(id, _)| id == appid) else {
        return Err(format!("no installed game with app id '{appid}' in '{name}' (see: corkscrew games {name})"));
    };
    let home = std::env::var("HOME").map_err(|e| e.to_string())?;
    let app = Path::new(&home).join("Applications").join(format!("{}.app", app_file_name(game)));
    let script = format!("exec {} launch {name} {appid}\n", me_quoted()?);
    let mut has_icon = false;
    build_app(&app, |new| {
        has_icon = shortcut_icon(&b, appid, new);
        // The bottle name and app id are checked to be shell-safe.
        write_app(new, game, &format!("{name}.{appid}"), has_icon, true, &script)?;
        if let Err(e) = shortcut_programs(&b, new, &["launch", name, appid]) {
            if app.join("Contents/MacOS/wine").is_file() { return Err(e); }
            eprintln!("note: {e}; the shortcut works, but macOS won't see it as a game");
        }
        Ok(())
    })?;
    println!("made {}{}", app.display(), if has_icon { "" } else { " (no Steam icon found for it)" });
    Ok(0)
}

/// Set by a shortcut's launcher: the shortcut's `.app` folder.
const SHORTCUT_ENV: &str = "CORKSCREW_SHORTCUT";
/// In a shortcut's `Contents/Resources`: this program's path, then the
/// arguments to run it with, one per line.
const SHORTCUT_FILE: &str = "corkscrew-launch";

/// In a shortcut's `Contents/Resources`: which launcher it has. A launcher
/// from before 2 drops what the app is opened with (`--status FILE`,
/// `-silent`), so such an app is remade before corkscrew opens it.
const LAUNCHER_FILE: &str = "corkscrew-launcher";
const LAUNCHER: &str = "2";

fn launcher_current(app: &Path) -> bool {
    fs::read_to_string(app.join("Contents/Resources").join(LAUNCHER_FILE)).is_ok_and(|v| v.trim() == LAUNCHER)
}

/// Where a `launch NAME APPID --status FILE` reports: `ok` once the game is
/// about to start or Steam has been asked for it, else what went wrong.
static STATUS: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

fn report(result: &Res<i32>) {
    if let Some(file) = STATUS.get() {
        let _ = fs::write(file, match result {
            Ok(_) => "ok",
            Err(e) => e,
        });
    }
}

/// In a bottle while Corkscrew.app has Steam running there: the app's path,
/// then the process id of its `steam NAME --wait`.
const STEAM_APP_FILE: &str = "steam-app";

/// The Wine loader inside the shortcut that started this program, if any.
fn own_loader() -> Option<PathBuf> {
    std::env::var_os(SHORTCUT_ENV).map(|app| Path::new(&app).join("Contents/MacOS/wine")).filter(|p| p.is_file())
}

const STAMP: &str = "Contents/Resources/corkscrew-engine";

fn refresh_own_shortcut(b: &Bottle, args: &[&str]) -> Res<()> {
    let Some(app) = std::env::var_os(SHORTCUT_ENV).map(PathBuf::from) else { return Ok(()) };
    let engine = b.engine();
    let needed = || {
        let conf = fs::read_to_string(app.join("Contents/Resources").join(SHORTCUT_FILE)).map_err(|e| e.to_string())?;
        if !conf.lines().skip(1).eq(args.iter().copied()) {
            return Err(format!("shortcut settings changed in {}; reopen it", app.display()));
        }
        let stamp = engine_stamp::snapshot(&engine)?;
        Ok(fs::read_to_string(app.join(STAMP)).ok().as_ref() != Some(&stamp))
    };
    if !needed()? { return Ok(()); }
    bundle::update_app(&app, needed, |stage| {
        eprintln!("refreshing Wine in {}", app.display());
        let err = |e: std::io::Error| format!("refreshing {}: {e}", app.display());
        fs::create_dir_all(stage.join("Contents/MacOS")).map_err(err)?;
        fs::create_dir_all(stage.join("Contents/Resources")).map_err(err)?;
        fs::copy(app.join("Contents/Info.plist"), stage.join("Contents/Info.plist")).map_err(err)?;
        let icon = Path::new("Contents/Resources/AppIcon.icns");
        if app.join(icon).is_file() {
            fs::copy(app.join(icon), stage.join(icon)).map_err(err)?;
        }
        shortcut_programs(b, stage, args)
    })
}

/// Make a shortcut a real program instead of a shell script. macOS lists an
/// app as a game only when its launcher is a compiled program, and counts the
/// game as that app only when the running program is inside it. So the
/// launcher becomes a copy of corkscrew (see `shortcut_stub`), and the bundle
/// gets its own copy of the Wine loader, with links to the engine's folders
/// that the loader looks for beside itself.
fn shortcut_programs(b: &Bottle, app: &Path, args: &[&str]) -> Res<()> {
    native_programs(b, app, args).inspect_err(|_| {
        // Back to a plain shell-script app: nothing may be left that makes
        // it look like one with its own Wine.
        let contents = app.join("Contents");
        for file in ["MacOS/wine", "MacOS/wineserver", "MacOS/launch.tmp", "bin", "share"] {
            let _ = fs::remove_file(contents.join(file));
        }
        for file in [SHORTCUT_FILE, LAUNCHER_FILE] {
            let _ = fs::remove_file(contents.join("Resources").join(file));
        }
        let _ = fs::remove_file(app.join(STAMP));
        let _ = fs::remove_dir_all(contents.join("lib"));
    })
}

fn native_programs(b: &Bottle, app: &Path, args: &[&str]) -> Res<()> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let contents = app.join("Contents");
    let err = |what: &str, e: std::io::Error| format!("couldn't set up {what} in the shortcut: {e}");
    fs::create_dir_all(contents.join("Resources")).map_err(|e| err("Resources", e))?;
    fs::write(contents.join("Resources").join(SHORTCUT_FILE), format!("{}\n{}\n", me.display(), args.join("\n"))).map_err(|e| err("the launch file", e))?;
    let engine = b.engine();
    let stamp = engine_stamp::snapshot(&engine)?;
    use std::os::unix::fs::symlink;
    fs::copy(engine.join("bin/wine"), contents.join("MacOS/wine")).map_err(|e| err("Wine", e))?;
    symlink(engine.join("share"), contents.join("share")).map_err(|e| err("share", e))?;
    // Wine starts further programs (Steam's games) with the loader it finds
    // from where ntdll.so really is: ../../../bin/wine. So Wine's own Unix
    // libraries are really here (hard links, which take no space; the others
    // load ntdll.so from beside themselves, and a second copy of it crashes),
    // `bin` leads back to MacOS, and the Windows libraries are linked.
    let lib = contents.join("lib");
    let unix = lib.join("wine/x86_64-unix");
    fs::create_dir_all(&unix).map_err(|e| err("lib", e))?;
    for dir in engine_stamp::entries(&engine.join("lib/wine"))? {
        if file_name(&dir) != "x86_64-unix" {
            symlink(&dir, lib.join("wine").join(file_name(&dir))).map_err(|e| err("lib", e))?;
            continue;
        }
        for f in engine_stamp::entries(&dir)? {
            let to = unix.join(file_name(&f));
            fs::hard_link(&f, &to).or_else(|_| fs::copy(&f, &to).map(|_| ())).map_err(|e| err("lib", e))?;
        }
    }
    symlink("MacOS", contents.join("bin")).map_err(|e| err("bin", e))?;
    // Wine looks for its server beside the loader.
    symlink(engine.join("bin/wineserver"), contents.join("MacOS/wineserver")).map_err(|e| err("wineserver", e))?;
    // Last, so a failure above leaves the working shell-script launcher.
    if engine_stamp::snapshot(&engine)? != stamp {
        return Err("Wine changed during the rebuild; try again".into());
    }
    fs::write(app.join(STAMP), stamp).map_err(|e| err("the engine stamp", e))?;
    let launcher = contents.join("MacOS/launch");
    let pending = launcher.with_file_name("launch.tmp");
    fs::copy(&me, &pending).map_err(|e| err("the launcher", e))?;
    fs::write(contents.join("Resources").join(LAUNCHER_FILE), LAUNCHER).map_err(|e| err("the launcher version", e))?;
    // Last and in one step: until here `launch` is the shell script.
    fs::rename(&pending, &launcher).map_err(|e| err("the launcher", e))?;
    Ok(())
}

/// When this program is a shortcut's launcher (a copy of corkscrew at
/// `X.app/Contents/MacOS/launch`), hand over to the real corkscrew to start
/// the shortcut's game. Returns only when it isn't one, or that fails.
fn shortcut_stub() {
    let Ok(me) = std::env::current_exe() else { return };
    let Some(app) = me.parent().filter(|p| p.ends_with("Contents/MacOS")).and_then(|p| p.parent()).and_then(|p| p.parent()) else { return };
    let Ok(text) = fs::read_to_string(app.join("Contents/Resources").join(SHORTCUT_FILE)) else { return };
    let mut lines = text.lines();
    let Some(real) = lines.next() else { return };
    use std::os::unix::process::CommandExt;
    // Then what the app was opened with (`open APP --args ...`).
    let e = Command::new(real).args(lines).args(std::env::args().skip(1)).env(SHORTCUT_ENV, app).exec();
    eprintln!("corkscrew: couldn't start {real}: {e}");
    exit(1);
}

/// This program's own path, in single quotes for a shell script.
fn me_quoted() -> Res<String> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    Ok(format!("'{}'", me.display().to_string().replace('\'', "'\\''")))
}

/// Fill in an app bundle: `Info.plist` and a `launch` shell script with the
/// given body. `has_icon` says `Contents/Resources/AppIcon.icns` is there;
/// `is_game` marks the app as a game, which macOS wants before it will turn
/// Game Mode on for it.
fn write_app(app: &Path, title: &str, id: &str, has_icon: bool, is_game: bool, script: &str) -> Res<()> {
    let macos = app.join("Contents/MacOS");
    fs::create_dir_all(&macos).map_err(|e| format!("can't make {}: {e}", app.display()))?;
    let plist = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict>\n<key>CFBundleName</key><string>{n}</string>\n<key>CFBundleExecutable</key><string>launch</string>\n<key>CFBundleIdentifier</key><string>local.corkscrew.{id}</string>\n<key>CFBundlePackageType</key><string>APPL</string>\n<key>CFBundleVersion</key><string>1</string>\n{icon}{game}</dict></plist>\n",
        n = xml_escape(title),
        icon = if has_icon { "<key>CFBundleIconFile</key><string>AppIcon</string>\n" } else { "" },
        game = if is_game { "<key>LSApplicationCategoryType</key><string>public.app-category.games</string>\n<key>LSSupportsGameMode</key><true/>\n" } else { "" },
    );
    fs::write(app.join("Contents/Info.plist"), plist).map_err(|e| e.to_string())?;
    let launcher = macos.join("launch");
    // CORKSCREW_PLAIN: this script is the whole app, so the corkscrew it runs
    // must not open apps (itself) in turn.
    fs::write(&launcher, format!("#!/bin/sh\nexport CORKSCREW_PLAIN=1\n{script}")).map_err(|e| e.to_string())?;
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
    Ok(())
}

/// Make `Corkscrew.app`, which starts Steam in one bottle: in `/Applications`,
/// or `~/Applications` when that one can't be written.
fn cmd_app(name: &str) -> Res<i32> {
    let app = make_app(&Bottle::open(name)?)?;
    println!("made {} (starts Steam in '{name}')", app.display());
    Ok(0)
}

fn make_app(b: &Bottle) -> Res<PathBuf> {
    // The first place that can be written: a file can be made beside it.
    let places = host_places();
    let writable = |app: &&PathBuf| {
        let probe = app.with_file_name(format!(".corkscrew-write-probe-{}", std::process::id()));
        fs::File::create_new(&probe).is_ok() && fs::remove_file(&probe).is_ok()
    };
    let app = places.iter().find(writable).or(places.last()).ok_or("HOME is not set")?.clone();
    make_app_at(b, &app)?;
    Ok(app)
}

/// Make this bottle's Corkscrew.app at exactly `app`.
fn make_app_at(b: &Bottle, app: &Path) -> Res<()> {
    let name = b.name.as_str();
    // macOS stops everything an app started as soon as its script ends, so
    // the script waits for Steam to come up and then for it to quit.
    let script = format!(
        "{me} steam {name}\nup() {{ ps ax -o command= | grep -q '[S]team/steam.exe'; }}\nn=0; until up || [ $n -ge 60 ]; do sleep 1; n=$((n+1)); done\nwhile up; do sleep 1; done\n",
        me = me_quoted()?,
    );
    // Marked as a game so Game Mode can come on for games started from Steam.
    build_app(app, |new| {
        fs::create_dir_all(new.join("Contents/Resources")).map_err(|e| e.to_string())?;
        fs::write(new.join("Contents/Resources/AppIcon.icns"), include_bytes!("../assets/corkscrew.icns")).map_err(|e| e.to_string())?;
        write_app(new, "Corkscrew", "app", true, true, &script)?;
        if let Err(e) = shortcut_programs(b, new, &["steam", name, "--wait"]) {
            if app.join("Contents/MacOS/wine").is_file() { return Err(e); }
            eprintln!("note: {e}; the app works, but macOS won't see its games as games");
        }
        Ok(())
    })
}

/// Steam's own icon for a game: `steam/games/<hash>.ico`, where `<hash>` is
/// also the name of the small `.jpg` in that game's library cache folder.
fn steam_icon(b: &Bottle, appid: &str) -> Option<PathBuf> {
    let steam = b.dir.join(STEAM_EXE).with_file_name("");
    let cache = steam.join("appcache/librarycache").join(appid);
    read_dir(&cache).ok()?.iter().filter(|p| p.extension().is_some_and(|e| e == "jpg")).find_map(|p| {
        let ico = steam.join("steam/games").join(p.file_stem()?).with_extension("ico");
        ico.is_file().then_some(ico)
    })
}

/// Put the game's Steam icon in the shortcut as `Resources/AppIcon.icns`.
/// False when Steam has no icon for it or macOS can't convert it.
fn shortcut_icon(b: &Bottle, appid: &str, app: &Path) -> bool {
    let Some(ico) = steam_icon(b, appid) else { return false };
    let res = app.join("Contents/Resources");
    if fs::create_dir_all(&res).is_err() {
        return false;
    }
    let out = res.join("AppIcon.icns");
    let done = Command::new("sips")
        .args(["-s", "format", "icns"])
        .arg(&ico)
        .arg("--out")
        .arg(&out)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    done.is_ok_and(|s| s.success()) && out.is_file()
}

fn cmd_kill(name: &str) -> Res<i32> {
    let b = Bottle::open(name)?;
    let mut s = wine_cmd(&b.engine(), &b.dir, &b.conf, "wineserver")?;
    s.arg("-k");
    run_wait(s)?;
    println!("stopped everything in '{name}'");
    Ok(0)
}

const USAGE: &str = "corkscrew: Wine bottles on Apple Silicon

  corkscrew doctor                      check the pieces are in place
  corkscrew create NAME                 make a new bottle
  corkscrew list                        show bottles
  corkscrew run NAME PROGRAM [ARGS]     run a Windows program in a bottle
  corkscrew steam NAME --install        install Windows Steam into a bottle
  corkscrew steam NAME                  start Steam in a bottle
  corkscrew games NAME                  list the Steam games installed in a bottle
  corkscrew launch NAME APPID           start one game (starts Steam if needed)
  corkscrew shortcut NAME APPID         make ~/Applications/<Game>.app for one game
  corkscrew app NAME                    make Corkscrew.app, which starts Steam in a bottle
  corkscrew set NAME KEY VALUE          renderer (wined3d|dxmt|dxvk|d3dmetal), msync (on|off),
                                        engine, steam_args, env.NAME,
                                        exe.APPID (start that game from this program),
                                        args.APPID (what to pass it),
                                        game.APPID.renderer, game.APPID.env.NAME (one game only;
                                        needs exe.APPID)
  corkscrew unset NAME KEY              remove a setting
  corkscrew kill NAME                  stop everything running in a bottle";

fn main() {
    shortcut_stub();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match a.as_slice() {
        ["doctor"] => cmd_doctor(),
        ["create", name] => cmd_create(name),
        ["list"] => cmd_list(),
        ["run", name, ..] => cmd_run(name, &args[2..]),
        ["set", name, key, value] => cmd_set(name, key, value),
        ["unset", name, key] => cmd_unset(name, key),
        ["steam", name, "--install"] => cmd_steam(name, true),
        ["steam", name, "--wait"] => cmd_steam_wait(name, &[]),
        ["steam", name, "--wait", "-silent"] => cmd_steam_wait(name, &args[3..]),
        ["steam", name] => cmd_steam(name, false),
        ["games", name] => cmd_games(name),
        ["launch", name, appid] => cmd_launch(name, appid),
        // From a terminal's `launch`, through the game's shortcut: the
        // terminal reads why it failed from this file.
        ["launch", name, appid, "--status", file] => {
            let _ = STATUS.set(PathBuf::from(file));
            let result = cmd_launch(name, appid);
            report(&result);
            result
        }
        ["shortcut", name, appid] => cmd_shortcut(name, appid),
        ["app", name] => cmd_app(name),
        ["kill", name] => cmd_kill(name),
        _ => {
            eprintln!("{USAGE}");
            exit(2);
        }
    };
    match result {
        Ok(code) => exit(code),
        Err(e) => {
            eprintln!("corkscrew: {e}");
            exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bottle_names() {
        assert!(valid_name("games"));
        assert!(valid_name("steam-2_test.1"));
        for bad in ["", "..", ".hidden", "a/b", "a b", "../x"] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn steam_manifest() {
        let acf = "\"AppState\"\n{\n\t\"appid\"\t\t\"3167020\"\n\t\"name\"\t\t\"Warhammer Survivors\"\n\t\"installdir\"\t\t\"x\"\n}\n";
        assert_eq!(acf_value(acf, "appid").as_deref(), Some("3167020"));
        assert_eq!(acf_value(acf, "name").as_deref(), Some("Warhammer Survivors"));
        assert_eq!(acf_value(acf, "missing"), None);
        assert!(valid_appid("3167020"));
        for bad in ["", "12a", "1; rm -rf ~", "12345678901"] {
            assert!(!valid_appid(bad), "{bad}");
        }
    }

    #[test]
    fn shortcut_names() {
        assert_eq!(app_file_name("Warhammer 40,000: Boltgun 2"), "Warhammer 40,000 Boltgun 2");
        assert_eq!(app_file_name("a/b\\c"), "a b c");
        assert_eq!(app_file_name("../.."), "Game");
        assert_eq!(xml_escape("Tom & <Jerry>"), "Tom &amp; &lt;Jerry&gt;");
    }

    #[test]
    fn conf_round_trip() {
        let c = parse_conf("# note\nrenderer = dxmt\nenv.FOO=a=b\nbroken line\n");
        assert_eq!(c["renderer"], "dxmt");
        assert_eq!(c["env.FOO"], "a=b");
        assert_eq!(c.len(), 2);
    }

    #[test]
    fn env_for_renderer() {
        let conf = parse_conf("renderer=dxmt\nmsync=off\nenv.DXMT_LOG_LEVEL=none\n");
        let env: BTreeMap<_, _> = wine_env(Path::new("/b"), &conf, Path::new("/t")).into_iter().collect();
        assert_eq!(env["WINEPREFIX"], "/b");
        assert_eq!(env["WINEDLLPATH_DXMT"], "/t/SharedSupport/renderer/dxmt/wine");
        assert!(!env.contains_key("WINEDLLOVERRIDES"));
        assert_eq!(env["DXMT_LOG_LEVEL"], "none");
        assert!(!env.contains_key("WINEMSYNC"));
        let conf = parse_conf("renderer=d3dmetal\n");
        let env: BTreeMap<_, _> = wine_env(Path::new("/b"), &conf, Path::new("/t")).into_iter().collect();
        assert_eq!(env["WINEDLLPATH_D3DMETAL"], "/t/SharedSupport/renderer/d3dmetal/wine");
        assert_eq!(env["CX_APPLEGPTK_LIBD3DSHARED_PATH"], "/t/SharedSupport/renderer/d3dmetal/external/libd3dshared.dylib");
        assert!(env["DYLD_FALLBACK_LIBRARY_PATH"].starts_with("/t/SharedSupport/renderer/d3dmetal/external:/t/Frameworks"));
        let plain: BTreeMap<_, _> = wine_env(Path::new("/b"), &BTreeMap::new(), Path::new("/t")).into_iter().collect();
        assert_eq!(plain["WINEMSYNC"], "1");
        assert!(!plain.keys().any(|k| k.starts_with("WINEDLLPATH")));
    }

    #[test]
    fn build_app_replaces_only_its_own() {
        let dir = std::env::temp_dir().join(format!("corkscrew-test-{}", std::process::id()));
        let app = dir.join("Game.app");
        let put = |new: &Path, text: &str| fs::write(new.join("Contents/Info.plist"), text).map_err(|e| e.to_string());
        fs::create_dir_all(app.join("Contents")).unwrap();
        fs::write(app.join("Contents/Info.plist"), "<string>com.someone.else</string>").unwrap();
        fs::write(app.join("keep"), "theirs").unwrap();
        assert!(build_app(&app, |new| put(new, "x")).is_err());
        assert_eq!(fs::read_to_string(app.join("keep")).unwrap(), "theirs");

        fs::write(app.join("Contents/Info.plist"), "<string>local.corkscrew.games.1</string>").unwrap();
        // A build that fails leaves the old app.
        assert!(build_app(&app, |_| Err("no".into())).is_err());
        assert!(app.join("keep").is_file());
        build_app(&app, |new| put(new, "<string>local.corkscrew.games.2</string>")).unwrap();
        assert!(fs::read_to_string(app.join("Contents/Info.plist")).unwrap().contains("games.2"));
        assert!(!app.join("keep").exists());
        assert_eq!(read_dir(&dir).unwrap().len(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn host_app_choice() {
        let app = |bottle: &str, wine| (true, format!("/usr/local/bin/corkscrew\nsteam\n{bottle}\n--wait\n"), wine);
        let free = (false, String::new(), false);
        assert_eq!(pick_host(&[free.clone(), app("games", true)], "games"), Ok(1));
        // Another bottle's app, an older script-only app, someone else's app:
        // taken, so none is made over it.
        assert_eq!(pick_host(&[app("other", true), free.clone()], "games"), Err(true));
        assert_eq!(pick_host(&[app("games", false), free.clone()], "games"), Err(true));
        assert_eq!(pick_host(&[(true, String::new(), true), free.clone()], "games"), Err(true));
        assert_eq!(pick_host(&[free.clone(), free], "games"), Err(false));
        assert!(launches("x\nlaunch\ngames\n42\n", &["launch", "games", "42"]));
        assert!(!launches("x\nlaunch\ngames\n420\n", &["launch", "games", "42"]));
        assert!(!launches("x\nlaunch\ngames\n42\n--extra\n", &["launch", "games", "42"]));
    }

    #[test]
    fn steam_login_log() {
        let done = "Client version: 1\n[ None ] Starting login\n[ WaitingForLibraryReady ] SetLoginState: Success - OK\n";
        assert!(steam_signed_in(done));
        // A new start after an old signed-in one isn't signed in yet.
        assert!(!steam_signed_in(&format!("{done}\nClient version: 1\n[ None ] Starting login\n")));
        assert!(!steam_signed_in(""));
        assert_eq!(etime_secs("01:05"), Some(65));
        assert_eq!(etime_secs("2-01:00:05"), Some(2 * 86400 + 3605));
        assert_eq!(etime_secs("x"), None);
    }

    #[test]
    fn per_game_settings() {
        assert_eq!(game_key("game.3115160.env.D3DM_MAX_FPS"), Some(("3115160", "env.D3DM_MAX_FPS")));
        assert_eq!(game_key("game.3115160.renderer"), Some(("3115160", "renderer")));
        for bad in ["game.x.renderer", "game.3115160", "renderer", "env.game.1.x"] {
            assert_eq!(game_key(bad), None, "{bad}");
        }
        let conf = parse_conf("renderer=d3dmetal\nenv.A=1\ngame.10.renderer=dxmt\ngame.10.env.A=2\ngame.10.env.B=3\ngame.20.env.A=9\n");
        let g = game_conf(&conf, "10");
        assert_eq!((g["renderer"].as_str(), g["env.A"].as_str(), g["env.B"].as_str()), ("dxmt", "2", "3"));
        let env: BTreeMap<_, _> = wine_env(Path::new("/b"), &g, Path::new("/t")).into_iter().collect();
        assert_eq!((env["A"].as_str(), env["B"].as_str()), ("2", "3"));
        assert!(env.contains_key("WINEDLLPATH_DXMT") && !env.contains_key("WINEDLLPATH_D3DMETAL"));
        let other = game_conf(&conf, "30");
        assert_eq!((other["renderer"].as_str(), other["env.A"].as_str()), ("d3dmetal", "1"));
        assert!(!other.contains_key("env.B"));
    }

    #[test]
    fn windows_paths() {
        let b = Path::new("/b");
        assert_eq!(win_to_unix(b, "C:\\Games\\My Game\\x.exe"), Some(PathBuf::from("/b/drive_c/Games/My Game/x.exe")));
        for bad in ["Z:\\x.exe", "C:\\..\\x.exe", "C:\\a\\\\x.exe", "x.exe", "C:\\"] {
            assert_eq!(win_to_unix(b, bad), None, "{bad}");
        }
    }
}
