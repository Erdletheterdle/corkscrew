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
                                        engine, steam_args, env.NAME, exe.APPID, args.APPID,
                                        game.APPID.renderer, game.APPID.env.NAME
    corkscrew unset NAME KEY            remove a setting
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

Building requires Rust 1.89 or newer. Run `cargo test` and `cargo build --release`.
Running Wine on Apple Silicon requires Rosetta 2.

Not done yet: a window, downloading the pieces itself.

corkscrew does not include or distribute Wine, Steam or Apple's D3DMetal.

## Game Mode

`corkscrew shortcut` and `corkscrew app` build app bundles that macOS can
recognize as games. The launcher hands control to the installed Corkscrew.
Each bundle has its own Wine loader and hard links to the engine's Unix
libraries, with copies used where hard links are unavailable.

Warhammer Survivors activated Game Mode in exclusive full screen on macOS
27.2 through these launch paths.

- Steam's Play button with Steam opened through Corkscrew.app.
- The game's direct-launch icon with Steam closed.
- The same icon with Steam already running through Corkscrew.app. In this
  case Corkscrew uses the host app's Wine loader.

The terminal commands use the same apps. `corkscrew steam NAME` opens
Corkscrew.app, and `corkscrew launch NAME APPID` opens the game's icon (for a
game with `exe.APPID`) or Corkscrew.app first (for a game Steam starts). An
app that isn't there yet is made. A game run as the terminal's own process
would get no Game Mode.

`launch` for a game with `exe.APPID` waits until the game closes and fails if
the game couldn't be started. How the game itself ended is not reported: its
exit code doesn't come back through the app.

Boltgun 2 also activated Game Mode through Steam's Play button and through
its direct-launch icon with Steam already open. In lock-screen tests, Game
Mode resumed automatically after unlock for Boltgun 2 with D3DMetal and
Warhammer Survivors with DXMT.

If Game Mode stays off after unlocking or switching apps, bring
the game to the front and return to macOS full screen. On macOS 26 or later,
press Command-Esc and check **Settings → Game Mode**. macOS remembers a
manual Off setting for that game. [Apple's Game Mode guide](https://support.apple.com/en-us/105118)

For the Metal HUD, use `corkscrew set NAME env.MTL_HUD_ENABLED 1` before
starting the game. DXMT showed a Game Mode line in the tested setup.
D3DMetal users can also inspect the system-wide notification state.

    notifyutil -g com.apple.system.game_mode_status_changed

On the test Mac a value of 1 accompanied an active session. This flag is
undocumented and does not identify the game. Use the Game Overlay to check
the foreground game. To see when macOS paused or resumed Game Mode, read
the policy log after returning to the game.

    /usr/bin/log show --last 5m --style compact --info --predicate 'process == "gamepolicyd" AND (eventMessage CONTAINS "Game mode status is now" OR eventMessage CONTAINS "Game mode disabled")'

## Updating shortcuts

Keep the installed Corkscrew binary at the path you used to create your apps.
After updating Wine or selecting a different engine for a bottle, quit Steam
and reopen Corkscrew.app or a game icon. Compiled shortcuts, including older
ones, refresh their Wine files on launch. The app path, icon and bottle
settings stay the same. For an older shell-script shortcut, rerun
`corkscrew shortcut NAME APPID` or `corkscrew app NAME` once.

Rebuilds swap complete bundles. If an older Corkscrew update was interrupted
and the app is missing, run its creation command again to restore the backup.

## Games whose launcher fails

Some games start through a small launcher program that fails under Wine
(Unreal's runtime check is one) while the game itself runs. Point the game at
its real program and `launch` and shortcuts use that, with Steam started first:

    corkscrew set games exe.3115160 'C:\Program Files (x86)\Steam\steamapps\common\Boltgun2\Boltgun2\Binaries\Win64\Boltgun2-Win64-Shipping.exe'
    corkscrew set games args.3115160 Boltgun2

Unreal games need their project name as the first argument, as their launcher
would pass it.

During a direct launch Corkscrew waits for Steam sign-in. After two minutes
the terminal or game shortcut offers Retry, Launch anyway (for offline play),
and Cancel. Unattended terminal launches continue after the timeout. The
bottle's `corkscrew.log` records the wait and timeout.

## Settings for one game

`game.APPID.renderer` and `game.APPID.env.NAME` override the bottle's renderer
and environment for one game:

    corkscrew set games game.3669620.renderer dxmt
    corkscrew set games game.3669620.env.DXMT_METALFX_SPATIAL_SWAPCHAIN 1
    corkscrew unset games game.3669620.renderer

They apply only to a game that has `exe.APPID` set, because corkscrew then
starts the game itself. A game that Steam starts inherits Steam's settings.
The Wine build and msync are per bottle: everything in a bottle shares one
Wine server.

Licence: MIT (see LICENSE). That covers corkscrew only, not the Wine, Steam or Apple pieces it drives.
