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

// Wine 11.0_1 from the same project starts no Windows process on macOS 27
// (Sikarugir issue #295); 10.0_8 works.
const DEFAULT_ENGINE: &str = "sikarugir-10.0_8";
const STEAM_EXE: &str = "drive_c/Program Files (x86)/Steam/steam.exe";
/// DLLs each renderer replaces in the bottle.
const RENDERERS: &[(&str, &[&str])] = &[
    ("dxmt", &["d3d11.dll", "d3d10core.dll", "dxgi.dll"]),
    ("dxvk", &["d3d9.dll", "d3d10core.dll", "d3d11.dll", "dxgi.dll"]),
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

// ---- running Wine ----------------------------------------------------------

/// The environment for one bottle, as (name, value) pairs.
fn wine_env(prefix: &Path, conf: &BTreeMap<String, String>, contents: &Path) -> Vec<(String, String)> {
    let get = |k: &str, d: &str| conf.get(k).cloned().unwrap_or_else(|| d.to_string());
    let fw = contents.join("Frameworks");
    let mut env = vec![
        ("WINEPREFIX".to_string(), prefix.display().to_string()),
        ("DYLD_FALLBACK_LIBRARY_PATH".to_string(), format!("{}:/usr/lib", fw.display())),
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
    let renderer = get("renderer", "wined3d");
    let mut overrides: Vec<String> = Vec::new();
    if let Some((_, dlls)) = RENDERERS.iter().find(|(n, _)| *n == renderer) {
        let names: Vec<&str> = dlls.iter().map(|d| d.trim_end_matches(".dll")).collect();
        overrides.push(format!("{}=n,b", names.join(",")));
        let wine_dir = contents.join("SharedSupport/renderer").join(&renderer).join("wine");
        env.push(("WINEDLLPATH".to_string(), wine_dir.display().to_string()));
    }
    if !overrides.is_empty() {
        env.push(("WINEDLLOVERRIDES".to_string(), overrides.join(";")));
    }
    for (k, v) in conf {
        if let Some(name) = k.strip_prefix("env.") {
            env.push((name.to_string(), v.clone()));
        }
    }
    env
}

fn wine_cmd(engine: &Path, prefix: &Path, conf: &BTreeMap<String, String>, tool: &str) -> Res<Command> {
    let exe = engine.join("bin").join(tool);
    if !exe.is_file() {
        return Err(format!("Wine build missing: {}", exe.display()));
    }
    let mut c = Command::new(exe);
    c.envs(wine_env(prefix, conf, &template_contents()?));
    Ok(c)
}

fn run_wait(mut c: Command) -> Res<i32> {
    let st = c.stdin(Stdio::null()).status().map_err(|e| format!("couldn't start Wine: {e}"))?;
    Ok(st.code().unwrap_or(1))
}

// ---- renderers -------------------------------------------------------------

/// Put the renderer's DLLs into the bottle (keeping Wine's own as backups), or
/// put Wine's own back for "wined3d".
fn apply_renderer(b: &Bottle, renderer: &str) -> Res<()> {
    let contents = template_contents()?;
    let pairs = [("x86_64-windows", "system32"), ("i386-windows", "syswow64")];
    let all: Vec<&str> = RENDERERS.iter().flat_map(|(_, d)| d.iter().copied()).collect();
    for (_, sysdir) in pairs {
        let sys = b.dir.join("drive_c/windows").join(sysdir);
        for dll in &all {
            let bak = sys.join(format!("{dll}.{BAK}"));
            if bak.is_file() {
                fs::rename(&bak, sys.join(dll)).map_err(|e| e.to_string())?;
            }
        }
    }
    let Some((_, dlls)) = RENDERERS.iter().find(|(n, _)| *n == renderer) else {
        return Ok(());
    };
    let src_root = contents.join("SharedSupport/renderer").join(renderer).join("wine");
    if !src_root.join("x86_64-windows").is_dir() {
        return Err(format!("renderer '{renderer}' isn't in the helper bundle"));
    }
    for (arch, sysdir) in pairs {
        let sys = b.dir.join("drive_c/windows").join(sysdir);
        for dll in *dlls {
            let src = src_root.join(arch).join(dll);
            if !src.is_file() || !sys.is_dir() {
                continue;
            }
            let dst = sys.join(dll);
            if dst.is_file() {
                fs::rename(&dst, sys.join(format!("{dll}.{BAK}"))).map_err(|e| e.to_string())?;
            }
            fs::copy(&src, &dst).map_err(|e| format!("copy {}: {e}", src.display()))?;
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
    let b = Bottle { name: name.to_string(), dir, conf: BTreeMap::from([("engine".into(), DEFAULT_ENGINE.into())]) };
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
    match key {
        "renderer" => {
            let known = value == "wined3d" || RENDERERS.iter().any(|(n, _)| *n == value);
            if !known {
                return Err("renderer must be wined3d, dxmt or dxvk".into());
            }
            apply_renderer(&b, value)?;
        }
        "msync" if value == "on" || value == "off" => {}
        "msync" => return Err("msync must be on or off".into()),
        "engine" => {
            if !root().join("engines").join(value).join("wswine.bundle/bin/wine").is_file() {
                return Err(format!("no Wine build named '{value}'"));
            }
        }
        k if k.starts_with("env.") && k.len() > 4 => {}
        "steam_args" => {}
        _ => return Err("settings: renderer, msync, engine, steam_args, env.NAME".into()),
    }
    b.conf.insert(key.to_string(), value.to_string());
    b.save()?;
    println!("{name}: {key}={value}");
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
        return Ok(0);
    }
    if !steam.is_file() {
        return Err(format!("Steam isn't in '{name}' (try: corkscrew steam {name} --install)"));
    }
    let log = fs::File::create(b.dir.join("corkscrew.log")).map_err(|e| e.to_string())?;
    let mut c = wine_cmd(&b.engine(), &b.dir, &b.conf, "wine")?;
    c.arg(&steam).args(b.get("steam_args", "").split_whitespace());
    c.stdin(Stdio::null()).stdout(log.try_clone().map_err(|e| e.to_string())?).stderr(log);
    c.spawn().map_err(|e| format!("couldn't start Steam: {e}"))?;
    println!("Steam is starting in '{name}' (log: {})", b.dir.join("corkscrew.log").display());
    Ok(0)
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
  corkscrew set NAME KEY VALUE          renderer (wined3d|dxmt|dxvk), msync (on|off),
                                        engine, steam_args, env.NAME
  corkscrew kill NAME                   stop everything running in a bottle";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match a.as_slice() {
        ["doctor"] => cmd_doctor(),
        ["create", name] => cmd_create(name),
        ["list"] => cmd_list(),
        ["run", name, ..] => cmd_run(name, &args[2..]),
        ["set", name, key, value] => cmd_set(name, key, value),
        ["steam", name, "--install"] => cmd_steam(name, true),
        ["steam", name] => cmd_steam(name, false),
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
        assert_eq!(env["WINEDLLPATH"], "/t/SharedSupport/renderer/dxmt/wine");
        assert_eq!(env["WINEDLLOVERRIDES"], "d3d11,d3d10core,dxgi=n,b");
        assert_eq!(env["DXMT_LOG_LEVEL"], "none");
        assert!(!env.contains_key("WINEMSYNC"));
        let plain: BTreeMap<_, _> = wine_env(Path::new("/b"), &BTreeMap::new(), Path::new("/t")).into_iter().collect();
        assert_eq!(plain["WINEMSYNC"], "1");
        assert!(!plain.contains_key("WINEDLLPATH"));
        assert!(!plain.contains_key("WINEDLLOVERRIDES"));
    }
}
