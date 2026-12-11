# corkscrew

A small Wine bottle manager for Apple Silicon Macs, written in Rust (no dependencies).
It drives Sikarugir's free Wine build and helper libraries; it does not bundle them.

    corkscrew doctor                    check the pieces are in place
    corkscrew create NAME               make a new bottle
    corkscrew list
    corkscrew run NAME PROGRAM [ARGS]   run a Windows program in a bottle
    corkscrew steam NAME --install      install Windows Steam into a bottle
    corkscrew steam NAME                start Steam in a bottle
    corkscrew games NAME                list the Steam games installed in a bottle
    corkscrew launch NAME APPID         start one game (starts Steam if needed)
    corkscrew shortcut NAME APPID       make ~/Applications/<Game>.app for one game
    corkscrew app NAME                  make Corkscrew.app, which starts Steam in a bottle
    corkscrew set NAME KEY VALUE        renderer (wined3d|dxmt|dxvk|d3dmetal), msync (on|off),
                                        engine, steam_args, env.NAME, exe.APPID, args.APPID
    corkscrew kill NAME

Everything lives under `~/Library/Application Support/Corkscrew`:

- `engines/sikarugir-10.0_8/wswine.bundle`: WS12WineSikarugir10.0_8.tar.xz from
  github.com/Sikarugir-App/Engines. Wine 11.0_1 starts no Windows process on macOS 27
  (Sikarugir issue #295).
- `template-1.0.30/`: Template-1.0.30.tar.xz from github.com/Sikarugir-App/Template
  (helper libraries, MoltenVK, DXMT, DXVK). It also contains Apple's D3DMetal 4.0b3
  (DirectX 11/12), used only when a bottle's renderer is set to d3dmetal. Apple's
  licence: Apple hardware only, non-commercial distribution only.
- `bottles/NAME`: one Wine prefix per bottle, with `corkscrew.conf` (key=value).
- `cache/SteamSetup.exe`: Valve's installer.

Needs Rosetta 2. Build: `cargo build --release`; tests: `cargo test`.

Not done yet: a window, downloading the pieces itself.

corkscrew does not include or distribute Wine, Steam or Apple's D3DMetal.

## Games whose launcher fails

Some games start through a small launcher program that fails under Wine
(Unreal's runtime check is one) while the game itself runs. Point the game at
its real program and `launch` and shortcuts use that, with Steam started first:

    corkscrew set games exe.3115160 'C:\Program Files (x86)\Steam\steamapps\common\Boltgun2\Boltgun2\Binaries\Win64\Boltgun2-Win64-Shipping.exe'
    corkscrew set games args.3115160 Boltgun2

Unreal games need their project name as the first argument, as their launcher
would pass it.

Licence: MIT (see LICENSE). That covers corkscrew only, not the Wine, Steam or Apple pieces it drives.
