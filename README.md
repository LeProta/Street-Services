# Street Services

![Rust](https://img.shields.io/badge/Rust-2024-orange)
![License](https://img.shields.io/badge/license-all%20rights%20reserved-red)
![Adult](https://img.shields.io/badge/content-18%2B-red)

Street Services adds classic street encounters to the game. It is a native mod written in Rust (`street_services.dll`, a Windows x64 cdylib).

Women wait at the game's own idle spots at night. Honk or pull up next to one, she gets in, you find somewhere quiet and pick a service. Prices depend on the district. Afterwards she walks back to her spot or leaves.

The mod doesn't need any other mod. Everything on screen goes through the game's native prompts.

> Adult content (18+). Unofficial project, not affiliated with Rockstar Games or Take-Two Interactive.

## Features

### Encounters
- 20 districts in three tiers (street/motel, nightlife/downtown, VIP), open from `21:00` to `05:00`. Rain thins the street out and a thunderstorm empties it. A few districts currently have no usable spot.
- In VIP districts, women only get into a sports or luxury car.
- Spawns use the game's scenario points (`GET_SCENARIO_POINTS_IN_AREA`) and, while you drive, the sidewalks of the road ahead. She is always on a sidewalk, far ahead of the car (`55–110 m` by default, with speed lead and off-screen preference to avoid pop-in). The mod checks the ground, the road, the view, nearby objects, parking spaces, shops and parked cars before using one.
- On a dry night the first woman in a district always shows up if there is a good spot in range. The next ones are random, based on the district and `frequency_scale` (`0` turns spawns off), up to `max_street_npcs` at once (5 by default, 1 to 8). They start to appear just before you enter a district.
- Each woman has her own idle pose. In a few places two of them may stand together.
- Call her with the horn or the hail key, or just stop beside her. A menu lists the three services with their prices, one button each. Cancelling ends the encounter.
- She walks to the window (with an exterior camera shot), opens the door and gets in. Then come the drive to a quiet place, the menu, the service, a short talk, and she leaves. She runs if something goes wrong.
- The service menu only opens after staying stopped briefly (`1.2 s`) in a genuinely discreet spot: away from traffic lights, crosswalks, open businesses, busy roads and curbs, witnesses, and passing traffic.
- Prompts sit in the bottom right corner and follow the game language (`GET_CURRENT_LANGUAGE()`). Nothing is drawn in the middle of the screen.

### Money and reputation
- Three services: Quick, Standard and Deluxe. The price depends on the district, the class of your car and `price_multiplier`. Services are counted in animation loops. They last about 38 s, 50 s and 74 s, and `service_duration_scale` changes that.
- Payment comes out of the in-game wallet. A service restores health, stamina and calm.
- You can take your money back from her body or by robbing her at gunpoint, at the cost of 30 reputation points. She sometimes steals a few bills herself: she pockets them on her way out and your character notices a bit later.
- Muggings happen, mostly in poor districts. One man, sometimes two, bare-handed or with a knife or a pistol, comes for you or for the parked car. She may be in on it, in which case she gets out, hits you and insults you. Parts of the accomplice's behavior still haven't been tested in game.
- The mod remembers how you treat people (`street_services_clients.ini`): rank, discount, a warmer greeting for regulars, refusals and a lasting recovery bonus.
  - At -30 every woman in that district refuses you until you are back to -15. You regain one point per minute of play.
  - Killing one, or taking money back from her body, costs 30 points. A killing always gets you refused in her district. Hitting or threatening one on the street counts too.
  - Regulars are never robbed or set up by an accomplice.
  - Jason and Lucia are tracked separately, and so is each district. The lasting bonus follows your best rank.

### Voices and lip sync
- Her lines come from an optional external voice pack (`street_services\voices\`, 1,935 active WAV files across 7 voice banks and 7 paired cry banks). She never uses the game's native voices.
- Jason and Lucia use their native game voices and native lip sync directly (no player WAV files required). Both characters share the exact same 16 spoken contexts, and Lucia skips an incoherent kissing take on `tip_dancer`.
- Voices are positioned in 3D: they fade with distance, pan with the camera, and sound muffled from outside a closed car.
- With `[voices] acoustics`, her voice also loses its highs behind a wall or far away, and echoes in rooms and tunnels. The settings come from measurements of the game's own pedestrians.
- Her lips (including all 116 pain and death cries) move with the lines when `street_services\voices\lips.bin` is installed.
- The controller vibrates during the oral service and at the end of every service (`pad_rumble`).

### Reactions and police
- Women on the street react to hits, gunfire, explosions, drawn weapons, dangerous animals, shocking scenes, being bumped into, greetings and taunts. Depending on the moment, the game or the mod decides whether she runs or goes back to her pose.
- Patrol cars and officers on foot matter, but only if they can see you. If bystanders watch for too long, someone calls the police.
- The car rocks during a service and the cabin light comes on in the menu. Turning the headlights off during a service is optional.

### Technical
- `street_services.ini` and `street_services_anims.ini` are reloaded every 2 seconds. You can add your own zones (`[zone.<id>]`) and forbidden areas (`[restricted.<id>]`).
- External animations are loaded from `street_services\animations\`. Without them she keeps the game's normal seated pose.
- First person (`F7`) isn't part of the mod. The only camera it adds is the exterior shot at the window.

## Requirements

| Component | Version / notes |
|---|---|
| OS | Windows 10/11 x64 |
| Game | The build whose hashes are listed in [`docs/TECHNIQUE.md`](docs/TECHNIQUE.md#binary-fingerprint-and-rvas) |
| Loader | Anything that loads native DLLs from the `mods\` folder |
| Build | Stable Rust with edition 2024, 64-bit Windows MSVC target (tested with `rustc 1.100.1`) |
| Animations and voices (optional) | `street_services\` folder next to the DLL, no other mod needed |

The native IDs, RVAs and binary fingerprints were only checked against that one build. Any other build is not supported.

Optional voice, lip-sync, and animation packs (`street_services\`) are not stored in this source repository. Check the [Releases](https://github.com/LeProta/Street-Services/releases) page for prebuilt downloads.

## Installation

1. Download `street_services.zip` from the [latest release](https://github.com/LeProta/Street-Services/releases/latest).
2. Extract `street_services.dll` and the `street_services\` folder to your `mods\` folder (`play\mods\` in the paths below).
3. Start the game. The mod creates `street_services.ini` and `street_services_anims.ini` with the default settings.

To update from `v0.0.7`, overwriting `street_services.dll` is enough. From an older version, overwrite both. Your settings and reputation are kept. If you update from `v0.0.6` or earlier, old player voice folders are no longer needed and are ignored; any legacy `player_voice_source` value maps to `native`.

Add it as a normal mod, not as a script hook. If your loader keeps mods somewhere else, copy the DLL there: settings, reputation and `street_services\` always sit next to the DLL. The log goes to `logs\` above a `mods\` folder, otherwise next to the DLL.

Files used by the mod:

| Path | Purpose |
|---|---|
| `mods\street_services.dll` | The mod. If the DLL is there twice under different names, only the first one loaded runs |
| `mods\street_services.ini` | Settings, created automatically and reloaded while you play |
| `mods\street_services_anims.ini` | List of animation clips, created if the clips are installed |
| `mods\street_services_clients.ini` | Reputation per character and district, created on first launch |
| `mods\*.ini.default` | Default values of the installed version, used to tell your changes apart during an update. Don't edit |
| `mods\*.ini.bak` | The file as it was before the last update. For the reputation file, the last backup |
| `mods\street_services\animations\` | Animation clips (`.zcd`) |
| `mods\street_services\voices\` | Optional external voice pack, cry banks, and `lips.bin` |
| `logs\street-services.log` | Mod log, started over at each launch. `debug_log = true` adds more detail |

## Building

For the author and people with written permission (see [License](#license)).

```powershell
cargo build --release
```

The DLL ends up in `target\release\street_services.dll`. The only direct dependency is `windows-sys`; the Win32 features it uses are listed in `Cargo.toml`.

## How to play

Drive up to a woman who is waiting. A native "Hail" prompt appears in the bottom right corner, unless she wants nothing to do with you right now. You can also stop next to her for about a second and she will come over on her own.

| Action | Default control |
|---|---|
| Hail | Your horn, or `E` (`hail_key`) |
| Accept at the window | Your confirm button (Cross / A), or `E` (`hail_key`) |
| Be nice | Your confirm button (Cross / A) |
| Quick | Your confirm button (Cross / A) |
| Standard | Square / X (`menu_standard_action`) |
| Deluxe | Triangle / Y (`menu_deluxe_action`) |
| Decline, be sarcastic, stop the service | Your cancel button (Circle / B) |
| Call it off on the way | Your cancel button when the car is stopped and "Quit" is shown, or `Backspace` (`cancel_key`) at any time |
| First person | `F7` (not part of the mod) |

On a keyboard, use the key the game draws next to each line. It follows your own bindings; by default that is Space, `X`, `F`, and `R` to decline.

A service you can't afford is greyed out. If you can't afford any of them, the prices stay up for about 3 seconds, then she gets annoyed and leaves.

Some car and world-context actions share buttons with the menu (exit, handbrake, camera, headlights, ducking, interaction/context prompts such as gas stations). They are blocked at the window, in the menu, during the talk and during the service, and active menus register at maximum prompt priority so Accept/Decline win over competing world prompts. During the service all other driving and character actions are blocked too, except "Quit" and looking around.

`horn_key`, `cancel_key` and `Enter` are only fallbacks for when the game's prompts or actions are missing. `cancel_key` also works while she is getting in and during the drive.

Keys and actions are set in `[controls]`. `menu_standard_action` and `menu_deluxe_action` are optional and not in the generated file. Anything listed in `disabled_controls` is blocked in the menu and during the service.

Prompts are translated into the game's 13 written languages, and `[general] language` overrides the choice. Russian, Japanese, Korean and Chinese only work if the game itself is set to that language, because the letters aren't loaded otherwise.

## Configuration

`play\mods\street_services.ini` is created on first launch with the default values and no comments. The mod picks up changes within about 2 seconds. UTF-8, UTF-16 and ANSI all work. An empty or locked file never replaces the settings in use.

When you update the mod, the next launch adds new options and new defaults to `street_services.ini` and `street_services_anims.ini`, and removes options that no longer exist. Values you changed, your zones and your comments are kept. If you had changed an option that was later removed, it stays in the file but does nothing. A value still equal to the old default moves to the new one. The reputation file isn't touched. To freeze a file, make it read-only. To start over, delete it.

| Section | Main settings |
|---|---|
| `[general]` | `enabled`, `debug_log`, `jason_only`, `language` |
| `[schedule]` | Opening hours (`start_hour = 21`, `end_hour = 5`), `allow_daytime_spawns`, `rain_spawn_scale`, `storm_blocks_spawn` |
| `[spawning]` | Spawn rate and distances, `max_street_npcs` (women at once), `prefer_offscreen_spawn`, `lean_poses` (experimental, not in the generated file) |
| `[encounter]` | Hail distance, delay after a refusal, doors, rear passengers, maximum tilt, `window_shot` (exterior shot at the window) |
| `[seclusion]` | What counts as a quiet place: search time, distance to the road (`seclusion_min_road_dist = 18.0`), witnesses (`seclusion_max_witnesses = 0`), moving traffic (`max_nearby_moving_vehicles = 1`) |
| `[session]` | `max_services_per_session`, `service_duration_scale` (length of the middle part of a service, 0.5 to 3.0, applied from the next service), patience in the menu, talk afterwards |
| `[economy]` | `price_multiplier`, `client_memory`, how much money you can take back |
| `[risks]` | Chance of a mugging (`ambush_chance`), of her being an accomplice (`accomplice_chance`) and of theft (`pickpocket_chance`), see below |
| `[police]` | `mode` (`off` / `realistic`), alert distances, witnesses, shocking event types, hostile animals, extra police models |
| `[ambience]` | Car rocking, controller vibration, cabin light, headlights |
| `[voices]` | Volume, lip sync (`lip_sync`), cries, muffling, acoustics, `player_voice_source` (`native` / `off`), whitelist/blacklist, folders |
| `[controls]` | Keys, controller actions, blocked actions, horn debounce |
| `[advanced]` | `experimental_scripted_anim`, `manifest_path`, `low_vehicle_max_roof`, `camera_rot_units` (`auto`, `degrees`, `radians`) |
| `[zone.<name>]` | Custom zone: `name`, `tier`, `x`, `y`, `radius`, `spawn_weight`, `require_vip_vehicle` (sports or luxury car only, on by default for the VIP tier) |
| `[restricted.<name>]` | Forbidden area: `x`, `y`, `radius` |

Risks by district:
- Muggings and theft use the configured value in poor districts and half of it in nightlife districts. They never happen in upscale ones. `ambush_chance` and `pickpocket_chance` both default to 0.06.
- `accomplice_chance` defaults to 0.25, which works out to 35% in poor districts, 15% in nightlife districts and never in upscale ones. Set it to 0 to turn accomplices off.

Voices:
- `enabled` turns the hooker voice pack on. If the pack is missing or her model is unknown, she stays silent and the log says why.
- `player_voice_source` defaults to `native` (the game's own voices and lip sync for Jason and Lucia); legacy values map to `native`, and `off` disables protagonist lines. `player_voice_whitelist` and `player_voice_blacklist` still filter contexts live.
- `lip_sync = true` enables lip movement for the external voice pack and cry banks (`lips.bin`).
- `acoustics = true` is the default even if the key is missing from the file.
  - A wall between her and the camera muffles her voice when one of them is indoors. If an open door connects them, her voice comes from the door instead.
  - The corner of a building changes almost nothing. Rooms and tunnels echo, and highs drop a little with distance.
  - Left/right separation is as strong as in the game.
  - Set it to `false` for the older, simpler sound. Measurements are in `docs/TECHNIQUE.md`.

With `jason_only = true` (default), encounters are paused while you play as Lucia. Set it to `false` and they work with her too, but the driver's `_male` clips are never played on her.

## Repository layout

```text
street-services/
├─ Cargo.toml, Cargo.lock
├─ LICENSE, THIRD-PARTY-NOTICES.md
├─ src/                  Mod source (Rust, cdylib)
├─ docs/TECHNIQUE.md     Technical notes (RVAs, natives, measurements)
└─ target/               Build output (generated)
```

Main modules in `src/`:

| Module | Purpose |
|---|---|
| `bootstrap.rs` | DLL loading, chainable `__scrt_common_main_seh` detour, native scanner, prompt text, entity pools |
| `config.rs`, `ini_update.rs` | INI parser, live reload, custom zones, settings updates |
| `zones.rs` | Leonida districts, base prices, hours and weather |
| `npc_spawn.rs`, `spots.rs` | Asynchronous spawning and choice of spots |
| `vehicle_interaction.rs` | Encounter state machine, vehicle classes, quiet places, police tension |
| `dialogues.rs`, `voice_pack.rs`, `voice_stream.rs`, `listener.rs`, `acoustics.rs`, `lips.rs` | Lines, hooker voice pack, audio playback, 3D sound, walls and echo, lip sync |
| `anim_bridge.rs`, `clips.rs`, `walk.rs`, `held.rs`, `camera_fp.rs` | Animations and clip loading, walking, held objects, window shot |
| `street_watch.rs`, `world_watch.rs`, `events.rs`, `rumble.rs` | Street reactions, police and witnesses, muggings, vibration |
| `economy.rs`, `reputation.rs`, `prompts.rs` | Wallet and prices, reputation, native prompts |

## Compatibility

- Other native mods: `mainCRTStartup` is left untouched for the loaders that check it. The trampoline is on `__scrt_common_main_seh`, and saves and restores the bytes it finds, so another mod's detour can be chained.
- `vicerpf_mods.dll`: not needed. If it is installed, its detour is chained.

## Known limitations

- Only one build of the game works, since the RVAs and fingerprints are specific to it.
- External voice lines, lip sync and animations need their optional files in the `street_services\` folder next to the DLL.
- Without the voice pack, the women are silent (Jason and Lucia still use their native game voices).
- Without the clips in `street_services\animations\`, the game's normal seated pose is used.
- Optional asset packs (`voices\`, `lips.bin`, `animations\`) are not included in the source repository.

## Documentation

[`docs/TECHNIQUE.md`](docs/TECHNIQUE.md) covers the architecture, RVAs and fingerprints, natives, encounter behavior and in-game measurements.

## License

All rights reserved. You may download the official release and play with it, for personal use. The code is public so it can be read, not reused. Apart from that, you may not copy, modify, redistribute or reuse any part of it, in any form, without written permission. See [`LICENSE`](LICENSE).

Clip loading (`src/clips.rs`) follows the method used by [vicerpf-modloader](https://github.com/0x000NULL/vicerpf-modloader), which stays under its own MIT license. See [`THIRD-PARTY-NOTICES.md`](THIRD-PARTY-NOTICES.md).
