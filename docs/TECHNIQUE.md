# Street Services: technical notes

These are the working notes behind `street_services.dll`, a native street encounters mod. It is a standalone Windows x64 Rust `cdylib` installed in `play\mods\`. It uses neither VISE nor VISF: `xinput1_4.dll`, `vise_core.dll`, `ViceHook.dll` and `bbc_mods.dll` are not needed and must not be there.

"Tested in game" means it was seen or measured in a running game. When something was only worked out, assumed or never tried, the text says so.

## Modules

| Module | What it does |
|---|---|
| `src/bootstrap.rs` | `DllMain` with no blocking I/O (skips the launcher), finds the game by a scan or a DLL notification, chainable one-shot trampoline on `mainCRTStartup` (`+0x056A_1EC8`), x64 detour engine that checks memory with `VirtualQuery` and verifies prologues, native scanner over `.pdata`/`.text` (6,820 handlers), script thread chosen through a `PLAYER_PED_ID` detour (`+0x0450_4480`), UTF-8 text for native prompts (`+0x029E_8D30` / `+0x056C_66E0`), read-only scan of the entity pools |
| `src/config.rs` | INI parser with no dependency. Reloads `play\mods\street_services.ini` when its `mtime` changes (checked every 2 s). Custom zones `[zone.<id>]` |
| `src/zones.rs` | 23 real Leonida districts from the game's own coordinates (`LowTier`, `NightlifeMid`, `UpscaleVip`), opening hours across midnight (`21:00–05:00`), weather (`GET_RAIN_LEVEL` plus the `weather.xml` hashes) |
| `src/npc_spawn.rs` | Non-blocking spawn with `CREATE_PED_ASYNC`, `pin`/`unpin`, `SET_ENTITY_VISIBLE`, female models per district tier, street idle scenarios. The game's TLS block is searched among those of the thread: it is the one that leads to a script program. `_tls_index` can't be used for this because the loader sets it to 0 |
| `src/spots.rs` | Where she appears. Points where the game makes pedestrians wait, rated by foot traffic, shops and light. Rejected on the road, at a street corner, at a traffic light, behind or against an object, or somewhere isolated or dark. No good point means no spawn. Object table: `src/street_props.bin`. Places that looked bad: `src/refused_places.csv` (last extended 25 Dec 2026). Places that look good despite the rules: `src/accepted_places.csv` |
| `src/vehicle_interaction.rs` | State machine (`WaitingForHail` → `ApproachingVehicle` → `BoardingVehicle` → `SeekingSeclusion` → `ServiceSelection` → `InService` → `ExitingPostService` / `FleeingAbort`), classes for 200 vehicles by 64-bit key, seclusion check, police tension, safety interruptions |
| `src/anim_bridge.rs` | Original to game skeleton map (`SKELETON_RETARGET_MAP`), external manifest (`street_services_anims.ini`), `Enter`/`Loop`/`Exit` phases, seat sync (`SET_SCRIPTED_ANIM_SEAT_OFFSET`), native fallback |
| `src/camera_fp.rs` | Exterior shot during the talk at the window (`WindowShot`, scripted camera, `[encounter] window_shot`). The mod's own first-person camera is unused: first person (`F7`) comes from outside the mod |
| `src/world_watch.rs` | 90 foot police models (from the game's model list) and line of sight from the car to a witness or officer, calibrated in game on the first scan |
| `src/reputation.rs` | Reputation per character and district (`play\mods\street_services_clients.ini`): rank, discount, greeting for regulars, ban from -30 to -15, lasting health recovery bonus. Saves are coalesced on a background writer thread (`street_services_rep_save`) so disk I/O never stalls the script thread |
| `src/ini_update.rs` | Updates installed `.ini` files with new defaults and keeps the player's settings |
| `src/events.rs` | One or two muggers who go for the parked car (in the menu or during the talk, never during a service), and the woman when she is their accomplice |
| `src/voice_pack.rs` | External voice pack in `play\mods\street_services\voices\`: 8 `s_f_y_hooker_*` banks installed, 7 in use (`1,819` WAVs after removing 66 exact SHA-256 duplicate `_fem` files), plus 7 paired `pain_female_normal_*` cry banks (`116` WAVs, `1,935` active WAVs total). Player folders (`player_jason\`, `player_lucia\`, or any `player_*`/`jason*`/`lucia*` folder) are ignored because Jason and Lucia use native game speech. Each woman gets one folder, drawn without replacement from her pool and kept across reloads. Lines rotate per bank and context, with `InService` fallback contexts rotated as one flat pool. The whitelist and blacklist apply live. WAV durations are cached at load time, so the script thread does no I/O |
| `src/lips.rs` | Lip sync for her lines and her 116 pain/death cries (`[voices] lip_sync`). Borrows one of the game's face clips in memory for the length of the line, then gives it back (`street_services\voices\lips.bin`, 2,199 entries, no Jason/Lucia tracks). Jason and Lucia use native game lip sync triggered by `PLAY_PED_AMBIENT_SPEECH_NATIVE` |
| `src/voice_stream.rs` | Real-time PCM through `waveOut` (audio thread, 4 buffers of 20 ms, flat ring-buffer echo, sample-rate-scaled cabin and echo filters, `WaveOut` reused across consecutive same-rate lines with a 6 s idle timeout). Gain, pan and low-pass are updated during the line, and a stop fades out over one buffer. Only mono or stereo PCM16 WAV, decoded within the bytes actually read. Other formats are skipped and logged |
| `src/listener.rs` | Listening point: real camera axes (`GET_GAMEPLAY_CAM_ROT`, or the window shot), distance curve, muffling in a closed car |
| `src/acoustics.rs` | What the place does to her voice (`[voices] acoustics`): walls, interiors, open doors, tunnels |
| `src/street_watch.rs` | What alarms each woman on the street (damage, gunfire, explosion, armed player, shocking event, animal) and how she returns to her pose. The reaction itself is the game's |
| `src/held.rs` | The object in her idle pose (phone, cigarette, blunt, drink). Put away or removed while she walks to a player who called her, kept when she leaves on her own |
| `src/rumble.rs` | Controller vibration during the oral service and at the end of each service (`[ambience] pad_rumble`) |
| `src/economy.rs` | Reads cash (`INVENTORY_OF_PED` + `ITEM_COUNT_BY_ID`), verified wallet debit (`local_inventory` + `pay_out`), prices (zone × vehicle × `.ini` multiplier), gradual recovery of health, stamina and calm, temporary bonus |

## Binary fingerprint and RVAs

Only the build with these hashes is supported. Everything below was checked on it.

- BLAKE3: `b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93`
- SHA-256: `e95020b2fa4a721db3df59fdecf75621730ac559d8835252f6c3b658d5a08993`
- PE timestamp: `0x6AF7_83D4` (`1794606036`)
- SizeOfImage: `0x0B06_D000`

| Symbol | RVA | Check | Used for |
|---|---|---|---|
| `mainCRTStartup` | `+0x056A_1EC8` | 14 entry bytes + 16 bytes after | One-shot trampoline, chains with other detours |
| `PLAYER_PED_ID` (native) | `+0x0450_4480` | `.pdata` scan + 7-byte prologue (`56 57 53 48 83 EC 30`) | One tick per frame on the chosen script thread |
| `pin` / `unpin` | `+0x0381_A110` / `+0x0205_D410` | 17/18-byte prologues | Keeps `CREATE_PED_ASYNC` tasks alive |
| Script thread program | `+0x003D_D2E0` | Whole function (24 bytes) before the call | Game TLS block, creation task tokens |
| `local_inventory` / `pay_out` | `+0x02ED_E700` / `+0x011F_C840` | 3/15-byte prologues | Wallet debit (`CURRENCY_CASH = 0x7C40_7083`) |
| `no_transaction` | `+0x0AB3_CD80` | `.data` + `VirtualQuery` | Empty transaction sentinel |
| `ped_pool` / `vehicle_pool` | `+0x0ABB_6918` / `+0x0ABB_E8C8` | `.data` + `ReadProcessMemory` (`VirtualQuery` costs 2 ms per GB of game heap on every call) | Read-only count of pedestrians and patrols |
| UTF-8 native prompts (`lock`/`unlock`/`lookup`/`set_literal`) | `+0x0000_4B40`, `+0x04D9_DAB0`, `+0x029E_8D30`, `+0x056C_66E0` (`lock_obj` `+0x0AAD_44E0`) | 4 prologues | Names and prices on the prompt stack in the bottom right |

## Compatibility

### How the game is found

Loaders differ in when they load mods, so `DllMain` covers both orders and arms the same trampoline on `mainCRTStartup`:

- the game is already mapped when the mod loads: one scan of the address space for its header;
- the game is mapped after the mod: `LdrRegisterDllNotification`. Windows reports every module it maps, whatever call was used, before any of its code runs.

The image is recognised by its PE timestamp and the bytes at its entry point. It may be larger than the original, because some loaders add sections behind the game's.

Both orders were checked in game up to the title screen, and on the real game image alone with two other native mods loaded before and after. A loader that copies the game into memory without Windows' own loader, after its mods, is not covered.

### Other native mods

`bootstrap.rs` saves the 14 bytes it finds at `mainCRTStartup` (`+0x056A_1EC8`) and restores exactly those. That chains an `FF 25` trampoline as well as a MinHook `E9 rel32` detour (`vicerpf_mods.dll`, through `LdrRegisterDllNotification`).

Loaders may replace some of the game's functions, such as its locks. Where the mod only calls a function, it accepts the original first bytes or a jump (`E9 rel32` or `FF 25`) that leads to executable memory. Any other bytes switch that feature off.

### Clip loading (`src/clips.rs`)

The 20 `.zcd` files in `play\mods\street_services\animations\` replace the dictionaries of the same name. No archive is rebuilt and `vicerpf_mods.dll` isn't needed.

The mod detours `RegisterStreamingFile` (`+0x0258_E220`, 61 bytes checked). The files go through the game's loose file reader (`+0x07BC_7FC0`), and their identifier is then registered in place of the archive's. The method comes from vicerpf-modloader 0.2.6 (MIT), and the files are made with `vicerpf mod pack --loose`. Tested in game on 26 Dec 2026: 20 of 20 clips registered, menu scene and exit played.

`street_services_anims.ini` (from `src/default_anims.ini`) is only created if the folder exists. The clips only play if no file was rejected (damaged, path too long, empty folder) and the game accepted all of them. Otherwise the game's own music clips would play in their place.

### First person

First person (`F7`) isn't part of the mod, which only creates a scripted camera for the window shot.

## Feature status

### Scripted animation

The `ScriptedAnimDesc` layout used by `PLAY_ENTITY_SCRIPTED_ANIM` (`0xB818_030E_885E_113A`) was decoded from `sub_1444F2930` and `sub_144A4E870` (secondary task mode `0x98`). `experimental_scripted_anim = true` in `play\mods\street_services.ini` turns it on for the 20 retargeted clips. The native fallback is always available.

### Her voice

She only uses the external pack (`play\mods\street_services\voices\`, `s_f_y_hooker_*`, PCM16 48 kHz mono `.wav`), from the moment she spawns until she disappears. The game's native voices are never used for her. `s_f_y_hooker_01_white_full_02` stays on disk but is not assigned (`DISCARDED_BANK`).

66 exact SHA-256 duplicate `sex_oral_fem` / `sex_generic_fem` WAV files were removed from the active banks (1,819 active hooker WAVs + 116 `pain_female_normal_*` cry WAVs = 1,935 loaded). For Lucia's `InService` lines, `npc_in_service_contexts` pairs `["sex_oral_fem", "sex_oral"]` and `["sex_generic_fem", "sex_generic"]`, and `pick_npc_line` rotates those fallback contexts as a single flat pool (`@InService:<ctx0>`) so a single unique `_fem` take does not repeat half the time.

98 of the 116 contexts are used, in the same situations as in the original game. The other 18 don't suit her or the mod: lines from other scripts, lines that name another character, or situations that never come up here. Phone lines need a `stand@cellphone@*` or `stand@drink@cellphone@*` scenario.

The white or black pool depends on the model. An empty pool or an unknown model means silence and an error in the log. One limit: the look of `*_mixed_*` models is drawn at spawn and no verified native reads skin tone, so their pool follows the most common tone in the portraits.

### Jason's and Lucia's voices

They only use their own native game voices and native lip sync, and only spoken lines (no breathing, effort or moaning, and they stay silent during a service). Both characters share the exact same 16 contexts from `pack/story000/story000.rpf/64ce3df5fae6cd2f.rpf` (`player_line_contexts` in `src/dialogues.rs`, equalized with `greet_general_female` and `defuse_whatever` on Lucia as well).

Lines are played directly via `PLAY_PED_AMBIENT_SPEECH_NATIVE` (`0xD72BDB9D71FB0122`, `+0x4BF3050`, decoded from `sub_142AAA9E0`) using a 12-`u64` request: `req[2]` = `joaat_partial(context) | (voice_hash << 32)` (`0x257E5BAC` Jason / `0x2FE5AF54` Lucia), `req[3]` = `variation.unwrap_or(0xFFFFFFFF) | (0xF85DD899 << 32)` (`SPEECH_PARAMS_AMBIENT`, so `IS_AMBIENT_SPEECH_PLAYING` tracks playback and native lip sync runs automatically), `req[4]` = `4 << 32`, `req[5]` = `2`, `req[7]` = `2 << 32`, `req[8]` = `0x0001010100000002`. Lucia's `tip_dancer` passes 1-based variations `2..=6` (`player_context_variation`), excluding take `01` (an incoherent kiss sound). `player_voice_source = native` is the default (legacy `pack` / `wav` / `extracted` values map to `native`; `off` disables protagonist lines). `player_voice_whitelist` and `player_voice_blacklist` filter the lines live.

Only one person speaks at a time (`Exchange`): an answer starts once the previous line has really ended.

### Menu and prompts

All options are native prompts in the bottom right corner, localized through `GET_CURRENT_LANGUAGE()`. There is no HUD text at the bottom center.

- The service menu shows four prompts at once (tested 25 Dec 2026). A prompt is only drawn if its action is active while driving. `INPUT_GAME_MENU_OPTION` and `INPUT_GAME_MENU_EXTRA_OPTION` aren't, which is why the mod uses `0x26A18F47` (X) and `0xF2BB78BB` (Y).
- `_UI_PROMPT_SET_PRIORITY` doesn't change the order of the lines, but controls which prompt wins when another world prompt shares the same button. Active encounter menus (window, services, chat, quit) register at priority `4` (`3000`, VeryHigh/Max) while ambient hail stays at `2` (`1000`, Normal), and active menu slots call `ENABLE_CONTROL_ACTION` + `SET_INPUT_EXCLUSIVE` so Accept/Decline beat competing world prompts such as gas stations. Judging from screenshots, the game goes from bottom to top through the list `9ea4b81d250db96d.zmt` in `data/control/common.rpf` (cancel is 6th, `0xF2BB78BB` 24th, `0x26A18F47` 55th), then through actions that aren't listed, in the order B, A, X, Y. In the real menu, on keyboard and controller, this gives Quick, Standard, Deluxe, Decline from top to bottom, with no line missing in four captures over 13 s. With `INPUT_CONTEXT_Y` the Deluxe line sometimes went missing. The cause is unknown.
- `IS_CONTROL_JUST_PRESSED` fires on press and `_UI_PROMPT_IS_JUST_PRESSED` on release. The mod reads the first, and the second only if actions can't be read, so one press gives one event. Live prompt handles are checked every 250 ms (`_UI_PROMPT_IS_VALID` / `_UI_PROMPT_IS_ENABLED`): a disabled slot is re-enabled in place and a dropped handle is re-registered with backoff.
- The nine actions in `blocked_controls` (the six car actions plus `INPUT_INTERACTION_MENU`, `INPUT_CONTEXT`, and `INPUT_CONTEXT_SECONDARY`) are blocked in every active prompt group except the hail prompt and "Quit" on its own during the drive. There, only the two on the Cancel button are blocked (`INPUT_VEH_DUCK` and `INPUT_VEH_HEADLIGHT_NEXT`), so he can still get out. Before this was added, holding Y (F) at the window opened the driver's door and put the player outside, and world context prompts (e.g. gas pump) could steal Cross / A. The block stays on during the service because the button used to choose may still be held. Retested by holding Y for 1.2 to 1.5 s at the window, in the menu and during the talk, on keyboard and controller: the driver's door doesn't move.
- While the mod's camera (`window_shot`) is on screen, the loader draws the first key bound to A (`Shift` by default) but keeps that key for leaning in the car. The mod reads it directly, only during that shot.
- The game fades a line's icon while its button is held. A service that costs too much has its text and icon greyed out all the time.
- `GET_CURRENT_LANGUAGE()` returns the JOAAT hash of `en`, `fr`, `es`, `es-mx`, `de`, `it`, `pt`, `pl`, `ru`, `ja`, `ko`, `zh-hans` or `zh-hant`, and the game's scripts compare it that way. Seen in the menu with the game in that language: French, Russian, Korean, Traditional Chinese. With Japanese or Simplified Chinese set in a copy of the settings, this game switches itself to English and the mod follows (`0x8659ED8` read in Simplified Chinese), so those two translations have not been seen in game. With the game in French, Cyrillic, Japanese, Korean and Chinese letters don't display.

### Other points

- `INPUT_GAME_MENU_*` hashes are confirmed. `INPUT_VEH_HORN` can be overridden in `street_services.ini` (`pad_horn_action`).
- For the head bone in a vehicle (`SKEL_Head = 31086`), the fallback local offset `(-0.42, -0.06, 0.56)` and the forward shift of `+0.11 m` may still need adjusting after in-game tests.
- `TASK_ENTER_VEHICLE` (`0xB92F_6357_3DF1_AF55`): no icon on the map or minimap at any point. If she hasn't got in after 10 s she gives up and goes back to the sidewalk. `SET_PED_INTO_VEHICLE` is no longer used.

## Natives

The identifiers come from NativeDB (`natives-1794606036.json`, PE timestamp `1794606036`), used only as reference data. Nothing links to `ViceHook.dll`. Every call goes through `rt.has_native(..)` and has a fallback.

The DB confidence column mixes the rating given by the database with what was checked in the game's scripts or in game.

| Native | ID / RVA | Cells | Confidence | Used for | If missing |
|---|---|---|---|---|---|
| `DISABLE_CONTROL_ACTION` | `0xF8630943_01664992` / `+0x4BC94F0` | 3 | verified-high | `[controls] disabled_controls` in the menu and during a service | nothing blocked |
| `GET_CAM_ROT` | `0xDAB18776_640694A8` / `+0x3CD0CA0` | 2 | corroborated | finding the camera's angle unit (`rot_units = auto`) | degrees |
| `GET_GAMEPLAY_CAM_COORD` | `0xF467A691_A6ACDFDF` / `+0x3CD1E40` | 0 | corroborated | listening point, muffling with an exterior camera | player position, no muffling |
| `HAS_ENTITY_BEEN_DAMAGED_BY_ENTITY` / `GET_PED_SOURCE_OF_DEATH` | `0xEEBC5379_84918413` / `0x147B8D73_6C3749B2` | 4 / 1 | corroborated, read in the game's scripts (541 and 11 calls), tested in game 26 Dec 2026 | did the hit or death come from the player or his car (reputation) | nothing counted |
| `GET_INTERIOR_FROM_ENTITY` | `0xA89B909E_4BE89767` | 2 | tried in game 24 Dec 2026 | effect of the place on her voice | rays only, no room echo |
| `GET_INTERIOR_FROM_PRIMARY_VIEW` | `0x0EDA39AA_4375D7E0` | 0 | tried in game 24 Dec 2026 | interior the camera is in | rays only |
| `GET_ROOM_KEY_FROM_ENTITY` | `0x14AD5039_F891B91F` | 2 | tried in game 24 Dec 2026 | two rooms of one interior: her voice comes from the door | voice comes from her, no loss |
| `GET_GAMEPLAY_CAM_ROT` | `0xA7D6A859_FDAD2D4A` / `+0x3CD1FC0` | 1 | corroborated | right and forward axes for listening | camera → player direction |
| `HAS_ENTITY_BEEN_DAMAGED_BY_ANY_PED` / `_VEHICLE`, `IS_PED_FLEEING` | `+0x3C0D050` / `+0x3C0D0B0`, `+0x4BD05E0` | 2 | corroborated | reason for a line, end of tracking for a woman who runs, abort in every phase of an encounter | `false` |
| `IS_SHOCKING_EVENT_IN_SPHERE` | `0xF9F29CAB_624B81E9` / `+0x3C0EF50` | 4 | corroborated | remark at a shocking scene | `false` |
| `IS_ENTITY_ON_FIRE` / `IS_ENTITY_IN_WATER` / `IS_ENTITY_UPSIDEDOWN` | `+0x3C0E2C0` / `+0x3C0E0A0` / `+0x3C0E6F0` | 2 | corroborated | refuses a car that is burning, in water or upside down | `false` (tilt still read with `GET_ENTITY_ROTATION`) |
| `IS_SPHERE_VISIBLE` | `0x05D67639_D16BE4A0` / `+0x3CD4A50` | 3 | corroborated | off-screen spawn (3 tries at most) | normal spawn |
| `_GET_PED_HAS_INTERACTED_WITH_PLAYER` | `0xBB4954CB_6B81BC0A` | 5 | guide, read in the game's scripts, types 54 (greet) and 31 (antagonize) measured in game | answering Jason on foot, with `GET_PLAYER_INDEX` `0x26A8372B_B81C7A4F` and `IS_ANY_SPEECH_PLAYING` `0xA05C6136_8D6F8DCA` (she waits until he has finished) | no answer |
| `CREATE_OBJECT_ASYNC` | `0xB5D93148_0F975EE7` | 11 | ViceHook recipe, task pinned like `CREATE_PED_ASYNC`, tested in game | bills in her hand during a theft | gesture without bills |
| `GIVE_ITEM_TO_PED_ASYNC` | `0xF6B90B9A_3B4F8493` | task | ViceHook recipe, tested in game 26 Dec 2026 (knife and pistol) | mugger's weapon, with `HAS_PED_GOT_WEAPON` `0x770BD743_72134FD0` and `SET_CURRENT_PED_WEAPON` `0xAB6883F3_52096D4D` | he fights bare-handed |
| `TASK_VEHICLE_DRIVE_WANDER` | `0x62CC82FF_B7FEBD6A` | 7 | read in the game's scripts (speed 20, style 1065095), tested in game 26 Dec 2026 | the mugger drives off | he stays at the wheel, then gives up |
| `GET_VEHICLE_NODE_PROPERTIES` | `0x578EFCBC_A05A775E` | 4 | inferred-medium, read in a game script, tested in game | how much traffic the game expects on the road in front of her | private alley rule skipped |
| `GET_SCENARIO_POINTS_IN_AREA` | `0x1421E34A_CBA13C48` | 4 | read in the game's scripts, tested in game | scenario points around the player (`src/spots.rs`), with exists `0x69186B2E_7BEB8A53`, position `0xDE9F8FD6_57BAD22C`, type `0x51978550_56DBAF4A`, active `0xA9FF9AF6_F33C92BE`, occupant `0xAC964F1D_A459A66A` | no spawn |
| Enable a point | `0xFB06C111_111B7D6C` | 3 | read in the game's scripts | closes her point to pedestrians, then reopens it | point left open |
| Ray and result | `0x5CE1AA79_C886F927` / `0xAEF704E2_12175383` | 8 / 6 | read in the game's scripts, tested in game | nothing between her and the road | no spawn |
| `SET_VEHICLE_LIGHTS` | `0x6AD35182_9D60F5F1` / `+0x4A93C10` | 3 | corroborated | `lights_off_in_service` (mode 1). Restored with mode 2, then 0 at night, because mode 0 alone leaves the lights off (measured in game). No verified getter | headlights unchanged |
| `DRAW_LIGHT_WITH_RANGE` | `0xF206D80B_2D261FB3` / `+0x3C07A90` | 7 | disassembled, seen in the game's scripts and in game | cabin light in the menu and during the talk (`cabin_light_in_menu`), redrawn every frame with cross-thread catch-up via the `PLAYER_PED_ID` hook (`gaps=0, max_gap=0` over 2,198 draws in game). Also by day, since no verified native reports a tunnel or covered parking. `SET_VEHICLE_INTERIORLIGHT` has no visible effect | no cabin light |
| `APPLY_FORCE_TO_ENTITY` | `0xCCC0F63B_0EA170A2` / `+0x3C05850` | 13 | corroborated | car rocking (`[ambience]`) | no push |
| `GET_IS_LOADING_SCREEN_ACTIVE` / `IS_SCREEN_FADED_OUT` / `IS_PLAYER_SWITCH_IN_PROGRESS` | `+0x3CCE040` / `+0x3CD4910` / `+0x445FE00` | 0 | corroborated | pause and loading guard | frozen `GET_FRAME_TIME` only |
| `ROLL_DOWN_WINDOW` | `0x295C2A6C_00FD3840` / `+0x4A8DA70` | 3 | inferred-medium (corroborated by `story000` scripts) | lowers the left (`0`) or right (`1`) window when she leans in | window unchanged |
| `ROLL_UP_WINDOW` | `0xDA11EA31_D6B94BA3` / `+0x4A8DB30` | 3 | inferred-medium (corroborated by `story000` scripts) | raises the window when she gets in, cancels or goes back | window unchanged |
| `IS_VEHICLE_WINDOW_INTACT` | `0xC1FA4ED3_F186EF59` / `+0x4A8ABD0` | 3 | corroborated | a window that isn't intact is neither lowered nor raised | `None` (assumed closed) |
| `SET_PED_CAN_ARM_IK` | `0xEC4B37BE_93C4B292` / `+0x4BD7EF0` | 3 | corroborated | not used, listed for reference. The driver's arms stay in the native pose | n/a |
| `SET_IK_TARGET` (`ik_part = 3 / 4`) | `0x90311326_3CD8863E` / `+0x4BD7220` | 11 | corroborated (disassembled at `0x144BE2B7A`) | head look only. Arms (`3 / 4`) are not called. Measured native pose: left hand on the wheel, right hand on the thigh | n/a |
| `SET_PED_SHOULD_PLAY_IMMEDIATE_SCENARIO_EXIT` | `0xADDBC5CF_0E3FC5AC` / `+0x4462480` | 2 | corroborated | leaves the idle pose as soon as she is called, if her hands are empty (otherwise it takes 3.5 to 18 s before she walks) | leaves at the end of the loop |
| `SET_PED_SHOULD_PLAY_QUICK_SCENARIO_EXIT` / `_FLEE_SCENARIO_EXIT` | `+0x4462560` / `+0x44623F0` | 5 | corroborated, seen in game | leaves a pose with an object without dropping it (the immediate exit drops the drink and deletes the rest) | immediate exit |
| `_GET_PED_REGISTER_PROP` | `0x743FFF14_B2F2D1C2` / `+0x445E630` | 4 | guide, seen in game | the object she holds | immediate exit |
| unnamed | `0x90BBF180_29130F9D` / `+0x4C12E30` | 4 | unnamed, seen in game | she puts her phone away with the game's gesture | phone removed from her hand |
| `TASK_ACHIEVE_HEADING` | `0x6780E0C2_6C46C5C8` / `+0x44C42E0` | 4 | corroborated, seen in game | she turns by moving her feet (window, back to her pose) | heading set directly |
| `_IS_PED_INTIMIDATED` | `0x47C1D415_A88864AA` / `+0x4BD0D20` | 2 | guide, seen in game | hands up on the way back: the mod stops telling her to walk | walk order repeated |
| `IS_ENTITY_ON_SCREEN` | `0x272487E0_9EC3EA2A` / `+0x3C0E320` | 2 | corroborated | beyond 75 m, deleted only when off screen, otherwise handed back to the game | deleted |
| `SET_CONTROL_SHAKE` / `STOP_CONTROL_SHAKE` | `0xECA72F2A_B74C7793` / `+0x4BDBE10`, `0xA1732372_C73E95CF` / `+0x4BDC380` | 3 / 1 | corroborated, measured in game | vibration (`0`, duration in ms, strength 0 to 255) | no vibration |
| `IS_USING_KEYBOARD_AND_MOUSE` | `0xD81D48E7_5A8E2B98` / `+0x4BD2520` | 1 | corroborated | no vibration on keyboard and mouse | no vibration |
| `FORCE_PED_AI_AND_ANIMATION_UPDATE` | `0xEDB7D5E5_DDF7BC7F` / `+0x4BC9FF0` | 4 | corroborated | shows the native seated pose on the very frame she takes her seat back without an end clip | one frame late |
| `IS_AMBIENT_SPEECH_PLAYING` | `0x66F84052_6F8D374B` / `+0x4BF5270` | 2 | corroborated (checked live on Jason) | end of the player's native line before she answers (`Exchange`) | measured clip length + 1.1 s |

## Rebuilding a clip

The conversion scripts (`retarget.py`, `chain_clips.py`, `head_still.py`, `hand_contact.py`, `leg_clearance.py`, `seat_hold.py`, `strip_hand_tags.patch`) are not in this repository. The procedure was checked on 26 Dec 2026: the T2/T3 exit clip and Jason's 9 clips came out byte for byte identical.

Without a name list, vicerpf refers to entries by `name64` (`vicerpf hash name64 <name>`). A top-level archive is hashed from its path without extension:

- `anim/ingame/gameplay/vehicles/clip_car` → `a64fade7d28339ae`
- `packs/base/models/metapeds_hand` → `349c9e7328f87e97`
- `packs/base/models/metaped_fragments` → `7966580c5fe53cbd`

An entry in a nested archive is hashed from its name alone (`ambient_femalebody` → `c9888b65009b33b7`).

From the game folder:

1. Make the donor: `vicerpf convert packs.rpf/349c9e7328f87e97.rpf -o <folder> --join 3362c040ab04a12e.zdd --skeleton packs.rpf/7966580c5fe53cbd.rpf/c9888b65009b33b7.zft --clip anim.rpf/a64fade7d28339ae.rpf/<dictionary name64>.zcd`
2. Retarget: `retarget.retarget(dump, <source clip>, <donor>.glb, <mod>/anim.rpf/anim/ingame/gameplay/vehicles/clip_car.rpf/<dictionary>.zcd.glb)`. `chain_clips.py` gives the slots and `sexnorm_veh_chain.json` is the dump. `clearance.json`, `leg_clearance.json` and `hand_contact.json` are read automatically. Run `head_still.py` afterwards on Jason's clips.
3. Pack: `vicerpf mod pack --out <folder> . <mod>`, then `vicerpf cat --exe <game exe> <folder>/anim.rpf/a64fade7d28339ae.rpf/<name64>.zcd`
4. For passenger clips with hand-on-thigh tags, apply `strip_hand_tags.patch`. Then add the 16-byte header: `RSC8`, `0x1F41`, size | 4, `1`.

### Fixes made on 26 Dec 2026

- T2/T3 exit. Her hands now stay on Jason's shoulders until 4.2 s, slightly lower than before. Her right hand used to pass through his face until 2.7 s (6 to 14 cm, in every car). It now stays at least 16 cm away (Windsor, buggy, Emperor). Her right leg was also fixed as it swings back over his thighs: between 2.8 and 4.2 s the gap went from 0-8 cm to 8-18 cm. Around 4.6 s her knee still brushes his thigh for about 0.15 s.
- Standard and Deluxe in reclined seats. The lean measured while getting into place was too small for the Infernus (shoulders 21 cm behind his pelvis during the act, 17 when seated), so her hands landed 14 cm short of his shoulders, on his mouth.
  - During the loop she now moves back or forward, at 5 cm/s at most, until her pelvis is 15.3 cm in front of the midpoint of his shoulders. That distance measured 14.3 to 15.6 cm across 8 cars. The setting is kept for the next act in the same car (`lap_trim_step`).
  - The last second of the entry already predicts where the loop will sit (2.2 cm further forward, ±1.4 cm over the 8 cars). The correction starts there, faster (16 cm/s at most), so the first act is already in place.
  - In the Infernus, her hands are 3 cm past his shoulders from the first second of the loop, against 17 cm short without the early start, and settle 4 cm past them instead of 14 cm short. In a 5-car run it was 3 to 4 cm.
- Jason's hand in Quick. The IK target is lowered until his hand is 10 cm above `SKEL_Spine2` (`hand_ik_trim_step`). In the Infernus his fist used to hang in the air 19 cm above it. Measured afterwards at 10 cm in all 5 cars.
- Jason's head. His upper-body clips left the neck and head on the tracks of the music clip they replaced, so he nodded to the beat (15 → 37 → 11° in 0.8 s). `head_still.py` holds them in the native driving pose, and his head now moves by 9° at most.

`CLEAR_PED_TASKS_IMMEDIATELY` is called with its first flag set to 1 when she leaves the seat for the menu scene. The game then keeps her place and the seat doesn't drop (measured in game). The sitting clip is `hold` in `street_services_anims.ini`.

## Engine behavior

### Angles

Entity rotation and heading natives use radians (from ViceHook's in-game notes). So does the scripted camera (measured in game). The mod checks this on first use with `SET_CAM_ROT(100)` + `GET_CAM_ROT`, and `[advanced] camera_rot_units` can force it.

### Pause

The game stops running mods while the pause menu is open (measured in game). On return, a gap of more than 350 ms between two ticks resynchronizes the keys. As a second guard, the mod watches for `GET_GAME_TIMER` standing still for two ticks in a row.

Voices are cut by a detected pause, a loading screen, a fade or a character switch. If no tick arrives for 250 ms, the audio thread silences them itself, and drops them after 2 s. If the audio output returns no buffer for 1 s, the line is dropped.

### Frame cost of the spot search

The search is spread over several frames, with the rays for one spot and the ground for four spots at most per frame. Measured on 24 Dec 2026: 1.3 to 4 ms at worst per frame, down from 40 to 80 ms. After the 27 Dec 2026 optimizations (single 60 m vehicle scan, cheap geometric filters before raycasts, combined ground material+Z call, zero-copy prop table parsing and binary-searched refused coordinates): **1.01 ms average, 2.30 ms max** across 150 searches while driving at 40–60 km/h. It costs more while an area is loading. The log gives the longest frame.

### Heuristics measured in game

- A ped counts as lying down below 0.35 m from the ground (standing 0.97 m, lying 0.15 m).
- Rough driving is 33 m/s or a 6 m/s drop. She warns him, waits 3 s, then flees.
- Car rocking at `1.0` gives 1 to 3° of roll.
- `low_vehicle_max_roof = 0.95` (top of the model): infernus2 at 0.62 and emperor at 0.88 are below, coquette at 0.98 and everything else are above.

### Not implemented

No verified native was found for radio volume or mute, player armor, the game's persistent stats, whether a convertible's roof is open, a ped's skin tone, or a cash pickup on the ground (`CREATE_PICKUP`).

## Settings files

`street_services.ini` and `street_services_anims.ini` are watched separately, every 2 s. An empty or locked file never replaces the settings in use and is read again once it is readable. UTF-8, UTF-16 and ANSI are accepted. A manifest changed during a scene applies to the next one.

At launch, `src/ini_update.rs` merges the player's file with the old and new defaults:

- A value equal to the old default moves to the new one.
- A different value, a zone or a comment from the player is kept.
- A new option is added.
- An option the mod no longer has is removed, unless the player had changed it. `pad_option_action` and `pad_extra_option_action` are in that case: still read, without effect, and no longer in the generated file.
- An option the player deleted doesn't come back.

The installed defaults are kept in `<name>.ini.default`. If that copy is missing, the mod uses those of the first published version (`src/released_settings.ini` and `src/released_anims.ini`, which must never be edited). The previous file goes to `<name>.ini.bak`. If the file is locked, empty or read-only, nothing is touched and the mod tries again at the next launch.

`street_services_clients.ini` is a save file and is never part of this. Any new format has to be read in `reputation.rs`. If it is locked, the mod doesn't rewrite it until it has been read again, then adds what happened in between. If it is empty or damaged, it is kept as `.ini.bad` and the last backup (`.ini.bak`) is used. If it is deleted, everything starts from zero.

If the DLL is in `mods` twice under two names, only the first one loaded runs.

## Spawning

### Pace

She takes a free point where the game makes pedestrians wait or lean, at least 22 m from another woman, best rated first (foot traffic, shops, street lights). Default distances are `distance_min = 55.0`, `distance_max = 110.0`, `despawn_distance = 150.0` with `prefer_offscreen_spawn = true`. While driving, only points ahead of the car count, and `effective_spawn_min_dist` adds a speed-proportional lead (`+2.2 s × speed`, capped below despawn range) so she appears far enough ahead to avoid pop-in; if she finishes loading on screen too close (`reveal_too_close`), the reveal is cancelled. Tested in game on 27 Dec 2026 across 5 districts at 40–60 km/h: 10 spawns at 81–122 m, 0 close pop-in. With no good point there is no spawn. The mod tries again after 3 s, or 1.5 s while driving if the district has nobody yet.

On a dry night, as long as the district has none of the mod's women, the first one comes without a draw and without waiting for the delay between two women (`first_always_comes`). The next ones, and all of them in the rain or by day (`allow_daytime_spawns`), are drawn at 0.55 × district weight × weather × `frequency_scale`. A failed draw is retried after 0.55 × `interval_secs`, and a spawn is followed by a wait of 0.65 × `interval_secs`.

The waits after a scare, police, gunfire or an encounter also apply to the first one. They keep running when he drives fast or leaves the district. `frequency_scale = 0` turns everything off. The random sequence changes at every launch (`launch_seed`). This pacing hasn't been tested in game.

### Position

She stands on a sidewalk, at most 7.5 m from the edge of the road, behind a curb at least 5 cm high and at most 1 m from where the asphalt starts. Her feet are never on asphalt or within 0.4 m of it, which rules out roads, bus lanes, driveways and parking spaces. Grass, dirt and gravel are out too: the game gives the ground material (`_GET_GROUND_Z_AND_MATERIAL_FOR_3D_COORD`, `0x004F7197441A49C1`). If that native is missing, only the road decides. Between equal ratings, the point closest to the road wins.

### Free space and view

Rays are cast at knee, hip, chest and head height. There must be nothing within 2.9 m in front of her (2.6 m diagonally) or 1.2 m to the sides, except the wall she leans on. No pole, tree, bollard, bench, chair, table, planter, bike or trash can from the map within 1 m, except behind her. A driver stopped in front of her sees all of her. Drivers coming from either side see more than half of her from 5 m away.

### Places refused by position

- 309 of the 469 points photographed on the 24 Dec 2026 tour, judged bad from the pictures
- 16 from the 25 Dec 2026 tour
- anything within 10 m of a bus stop on the game map near a district (284 signs and shelters)

### Places accepted by position

`src/accepted_places.csv` holds 11 points that the rules refuse but that look fine in the pictures, near a suitable place. Only the checks of the moment still apply: free space, no empty car in front of her, police, gunfire, distances. For the 5 in parking lots, a second position says where the car stops, replacing the nearest road, and she turns towards it. Not tested in game with the mod.

### Someone already there

A point is skipped if anyone (pedestrian, body, player on foot) is within 1.5 m at the same height (1.5 m). The spawn is cancelled if someone arrives while her model loads. Both values are assumed. The place of a woman who left in a car stays reserved (22 m). Not tested in game.

### Two women together

At Stockyard, Jack of Hearts, NINE1NINE & The Vault and Tamarro Bar, one spawn in 4 is drawn for two women. They stand 2.5 to 8 m apart on the same sidewalk, at the same height (1.5 m), with two different models. The second goes through all the same checks, and if there is no second good point the first stays alone. A third keeps 22 m from both. A pair counts as two towards the limit of 3, which is fixed in the code. Neither stands within 1 m of the other's path to the car, nor within 0.5 m of the drivers' line of sight (assumed values).

When he honks or stops in front of two women, the one closest to a front window comes and the other keeps her pose. When the first goes back, the other won't come on her own for 15 s, only if she is called.

### Surroundings

There must be something alive nearby: a serving shop within 26 m, a bar, motel or open shop within 50 m, or 14 pedestrian points within 25 m. An alley without shops or without street lights is refused.

Parked cars: she is never in front of a parking space from the map or the next one in the row, even when empty (6.5 m to each side), nor between two spaces on the same side (12 m each way), nor in front of a vehicle with no driver, measured to its edge. A car that is moving or waiting at a light has a driver and doesn't count.

Also refused:

- a traffic light within 14 m or a crosswalk sign within 7 m
- a street corner (two roads more than 30° apart)
- a construction site within 4 m
- a place with no street light within 25 m, no wall light within 8 m and no shop
- a pole, tree, trash can or hedge in front of her

Objects, parking spaces and open places come from the game map (`src/street_props.bin`). Outside the 23 districts they are unknown, so only the ground, the road, the view, vehicles, serving shops and pedestrian points count.

### Police nearby

Nobody spawns near a police car (`police_alert_radius`) or within 25 m of an officer on foot, including models from `police_ped_models`.

### End of the night

Outside opening hours (unless `allow_daytime_spawns` is on) or during a thunderstorm (`storm_blocks_spawn`), waiting women leave one at a time, every 2.5 s.

## On the street

### Who decides

While she waits or walks back, her events are no longer blocked. The game decides whether she looks, raises her hands, walks away or runs, as it does for any pedestrian. The mod only works out the cause so she can say the right line (hit, gunfire or explosion within 45 m, weapon drawn on foot within 12 m and in sight, shocking event) and remembers it for 8 s. When the game makes her run, she is handed back to it with no extra task. Only the closest woman speaks. If she runs with no known cause, she says one frightened line (`generic_frightened_high`, `generic_shocked_high`).

### Gunfire

A bullet or impact within 45 m counts, whoever fired it (`IS_BULLET_IN_AREA` / `HAS_BULLET_IMPACTED_IN_AREA` with the last flags at 0; at 1 the game only returns the player's bullets, measured in game). So does an explosion.

### Aiming at her

The mod adds no task. She raises her hands like any pedestrian once she sees the weapon pointed at her (not if her back is turned or something is in the way), for about 4 s, then the game makes her leave. Pedestrians usually hold 8 to 12 s. The difference comes from her game voice being cut: with the voice restored she holds for 8.4 to 11 s (3 tries). It was left as is so that no game voice is ever heard from her. On the way back, the mod holds its walking orders while her hands are up.

### Greeting and antagonizing

This uses the game's own Greet and Antagonize, with right click held, on foot and unarmed. She answers with her pack voice when he has finished.

- Repeated greetings: `generic_hi` or `generic_hows_it_going`, `chat_state`, `chat_resp`, `generic_bye`, then `generic_whatever`. If she is upset or he is banned from the district, it is `generic_whatever` from the start.
- Repeated taunts: `generic_insult_med`, `generic_insult_high`, then `provoke_generic` or `generic_curse_med`.

The exchange resets after 30 s. She says nothing when in danger or released by the mod. A provoked woman may walk up and shove him. That is the game's doing, as with any pedestrian.

### Staring

If he stands within 4 m, on foot, unarmed and facing her, she makes a remark after 7 s (`see_weirdo`, or `see_weirdo_phone` on the phone), then not again for at least 32 s. She keeps her pose. A reaction to danger, a hit or any other line always goes first.

### Bumping into her

`bump`, then `generic_insult_med`, then `provoke_bumped_into` if he does it again within 20 s.

### Dangerous animals

While she waits, the mod gives no orders and the game decides. She only has a frightened line if she really runs. During an encounter, outside the car, she leaves only if the animal attacks someone within `hostile_animal_radius` (game event 147, 15 m by default). That event was never seen in tests, even with an alligator charging.

### Idle poses and objects

- Leaning on the phone (`0x289A69E5`) is only used on a game point made for it, with that point's position and heading, facing the road. If she comes back more than 0.3 m from the wall, she phones standing up. Four other leaning poses are still experimental (`lean_poses`, off, not in the `.ini`).
- When the player calls her, she puts her phone away with the game's gesture, and any other object is removed from her hand while she walks. No game gesture was found for throwing away a cigarette or putting down a drink. If she leaves calmly (daylight, storm) she keeps the object. When she flees, is hit or dies, the game decides. Back at her spot she takes her pose and object again (drink + phone becomes phone only).

### Going back to her pose

The game doesn't put her back by itself (measured). If she has been out of her pose for 6 s without a reason (not fleeing or fighting, no recent weapon or gunfire, no player on foot within 2.5 m), she goes back. If the pose still won't start, which happened at one spot, the wait doubles each time, up to 96 s.

A half turn takes about 3 s. If she hasn't finished after 5 s she takes her pose facing whichever way she is, without being snapped round.

If an empty car stays in front of her for 10 s, she walks away. This never applies to the player's last car, or during an encounter.

## The encounter

### Walking (`src/walk.rs`)

To the window, from the driver's side to the passenger door and back to the sidewalk, she follows the game's path from the start (`TASK_GO_TO_COORD_ANY_MEANS`). She only walks in a straight line (`TASK_GO_STRAIGHT_TO_COORD_RELATIVE_TO_ENTITY`) for the last 1.5 m, if nothing is in the way. The target window follows the car, with a new order when it moves by more than 0.5 m, at most twice a second.

If she stands still for 1 s without turning or raising her hands, she gets the same order once more, then sidesteps and continues, straight ahead if the game finds no path (2.5 s of patience at the start, 2 s after each order). The way back is abandoned after 18 s plus the walking time (1.7 m/s measured). A calm departure is `TASK_WANDER_STANDARD`, driven by the game.

If she doesn't reach the window within 18 s, she leaves without a word. The impatient line is kept for a player who makes her wait.

### Getting in

From the left window she goes round two corners of the car, and the order to get in is only given on the passenger side. Otherwise `TASK_ENTER_VEHICLE` drags the driver out (seen in game). It uses the flags from the original script (`0x800001`). Without them, if the door is blocked, she would walk round and pull the driver out (seen in game).

The game reports a blocked passenger door with `IS_ENTRY_POINT_FOR_SEAT_CLEAR` (tested in game). If it is blocked for 2 s in a row, or she still isn't seated after 10 s (the original delay), she gives up, says so (`hooker_declined`) and goes back to the sidewalk. Nothing is paid. She is never forced into the seat anymore.

### Getting out with a blocked door

Seen in game: with nobody at the wheel, the game slides her across and she gets out on that side, animated. With someone at the wheel, it puts her outside at once without taking his place. The exception is flag 256 (frightened exit), which leaves her seated, so `leave_flags` avoids it in that case. Don't use `TASK_SHUFFLE_TO_NEXT_VEHICLE_SEAT` (`0x4259BC148557FDF6`) here, because it throws the driver out.

As a last resort, after about 6 s she is placed outside at a safe spot given by the game within 3.5 m. On a road there is none, so she goes to the driver's side if the game says that door is clear. If both sides are blocked she stays in the car. Log: `exit door blocked after timeout`. The driver's side hasn't been tested in game.

### Doors and restored state

Doors are only unlocked if the state read is 2, and locked again at the end of the encounter or when she leaves, unless the state changed meanwhile. Each unlocked car is tracked separately. While a thief is after one of them, it stays unlocked until the mugging is over. If he is at the wheel by then, the state isn't restored.

Handbrake, headlights, doors, window, camera and health recovery are only restored if the mod changed them, on the vehicle or character concerned.

Some things can't be read back:

- Headlights: if he had turned them off by hand before a service with `lights_off_in_service`, they come back on at night.
- Health recovery multiplier: reset to 1.0, also when the player dies, because the game keeps his ID and the multiplier.
- Window position: an intact window the player had lowered is raised when she leaves.

`HAS_ENTITY_BEEN_DAMAGED_BY_*` doesn't clear itself, so only new damage counts (since she arrived on the street, or since the encounter began). A second hit of the same kind is detected from lost health (`DamageWatch`), on the street, during the encounter and after release.

### Length of a service

The original `pb_prostitute` script counts loops rather than seconds, and so does this mod: entry and exit at the length of their clips, and in between a whole number of turns of the middle clip (`ServiceTier::loop_turns`).

| Service | Loops | Middle part | Total | Total before this change |
|---|---|---|---|---|
| Quick | 2 × 14.50 s | 28.0 s | 38.2 s | 16.7 s |
| Standard | 7 × 4.77 s | 32.4 s | 50.1 s | 24.7 s |
| Deluxe | 12 × 4.77 s | 56.2 s | 74.0 s | 32.0 s |

The middle clip starts 0.5 s before the middle phase and stops 0.5 s after it (`CLIP_HANDOFF_SECS`), so the exit takes over at the end of a loop. Without clip lengths in the manifest (native seated pose), the duration is the same.

`[session] service_duration_scale` (optional, 1.0, limited to 0.5-3.0) multiplies the number of loops, rounded, at least one. It is read when a service starts (`AnimController::fix_service_timing`), so a change made during one applies to the next. Animation, timer, recovery, voices, vibration and rocking all use this duration. Total recovery hasn't changed, it is spread over the new length (`economy::recovery_step`).

### Ending or interrupting it

- If he gets out during the drive, while she is still boarding before sitting, in the menu or during the talk, she leaves calmly (`ReturnToStreet` / `CancelCalmly`, `Parting::WalkedOff`, `generic_whatever`). It counts neither as mistreatment nor as a kind goodbye. During a service she gets scared.
- During the drive, "Quit" appears once the car has been stopped for 0.5 s in a bad place, and `pad_cancel_action` is only read then. `cancel_key` works for the whole drive.
- With a patrol in sight in the menu, nothing can be paid, the waiting time stops counting, and she says one frightened line per patrol (even when `affordable_mask == 0`, patrol tension still runs before any no-funds timeout). When patrol tension or witness alert reaches `1.0` (`RaiseWantedByPolice`), the scene runs a fast outro and Jason plays `PlayerLine::Danger`, matching `AbortAndFlee(Police)`. `mode = off` doesn't do any of this.
- During a mugging the menu and talk are hidden, nothing can be paid or answered, the car's keys work and the waiting time is frozen (including `PostServiceChat` on `snap.attacked`, and `offer_now` is suppressed under patrol, ducking or ambush). If he calls another woman during a mugging or within 4 s after it and she would refuse, she says nothing, with no insult and no delay.
- Calm aborts (`PlayerArmed`, distant gunfire beyond 25 m) emit `LeaveVehicle { flee: false }` so she walks away without panicking; close gunfire, assault or vehicle emergencies emit `flee: true`. A calm exit while moving fast (`> 3.5 m/s`) skips door-blocked teleportation in `FinishCleanly`.
- `LightBump` stays silent when parked or during `InService`, and `AbortReason::VehicleTowed` triggers `PlayerLine::Danger`. After `InService`, `ServiceRoundDone` queues `ServedGoodbye` behind any playing `sex_finished` clip (`say_after_exit`) so it is never cut mid-word or duplicated; `Sarcasm` drive-off sets `left_rolling` and skips friendly `generic_bye`.
- `F7` during a service stops the driver's clip until the next one.
- A hit or a vehicle impact on her stops everything in every phase, from the approach to the talk. The exception is damage from an accident while driving, which goes through the collision warning.

Tested in game on 26–28 Dec 2026: getting out in the menu, "Quit" during the drive, a foot patrol in the menu (`mask=0b000` -> `0b111` -> `police called` -> `outro fast=true` -> `EmergencyPoliceReport` + `Danger`), `F7` in the menu, dangerous driving, menu/chat/decline, accomplice theft, all 16 Jason + 16 Lucia native speech contexts, all 5 cry/death lip-sync samples, and live seclusion checks under default settings (0 mod errors, 60 FPS steady: `ms_median = 16.67 ms`, `ms_p99 = 17.31–17.39 ms`). Not tested in game: `F7` during a service, another woman staying silent within 4 s after a mugging, and Lucia's flat-pool `InService` `_fem` rotation.

### Seclusion checks

Before `ServiceSelection` opens, the car must be stopped for `SECLUDED_DWELL_SECS = 1.2` s in a spot accepted by `evaluate_seclusion`:

- Defaults: `seclusion_min_road_dist = 18.0`, `seclusion_max_witnesses = 0`, `max_nearby_moving_vehicles = 1`.
- Embedded map landmarks (`spots::exposed_reason`, 3 binary searches in $O(\log N)$ over sorted `street_props.bin` arrays) reject `TrafficLight` (12 m, 750 lights), `Crosswalk` (10 m, 999 signs), and `OpenBusiness` (10 m, 270 storefronts) as `SeclusionStatus::TooExposed`.
- Shared `is_road_rejected` checks both `evaluate_seclusion` and `scan_spot`: rejects `on_road` when `road_density >= 2` or `dist_to_road_node < seclusion_min_road_dist`, and rejects curbs (`!on_road && dist_to_road_node < 9.0 && road_density >= 3`).
- `scan_spot` filters squared distances and facing cones (`is_facing_ped`) before `standing(p.pos)` (`GET_GROUND_Z_AND_NORMAL`), and short-circuits remaining civilian/emergency ground and LOS raycasts (outside `debug_log`) once `restricted || exposed || road_rejected` or `witnesses > seclusion_max_witnesses` — police detection and moving-traffic tracking always run. `last_scan_log` tracks `(SeclusionStatus, usize, bool)` and resets in `cleanup()`.
- Tested in game on 28 Dec 2026 with default settings: curb of busy avenue (`density=9`) -> `OnMainRoad`; traffic light -> `TooExposed`; open night business -> `TooExposed`; main avenue (`density=9, traffic=3`) -> `OnMainRoad`; crosswalk -> `TooExposed`; secluded lot (`seen=0, traffic=0`) -> `Secluded` -> menu opened after ~1.5 s dwell.

### When she doesn't want him

If she was insulted or shoved, she refuses for `refusal_cooldown_secs`. After her last service (`max_services_per_session`) she won't come back to that character for as long as she exists, and declines calmly if he calls (`generic_no`, `hooker_declined`).

If she was refused or left without an answer at the window, she only comes back on her own once the car has gone beyond `hail_distance` + 2 m. Calling her always works. While she would refuse, she doesn't hail the car, and the "Hail" prompt is hidden during the refusal delay. It is also hidden if he isn't driving.

If the car is still rolling there is no refusal and no delay: the call is kept for 4 s and counts once the car stops (1.3 m/s).

Being refused at the window and coming back after driving away was tested in game. The rest wasn't.

### Exterior shot

Only used at the window. It doesn't open if `HAS_ENTITY_CLEAR_LOS_TO_COORD` (same calibration as for witnesses) finds something between the car and the camera, and it is cut at once if `F7` turns on. After that the view is checked every 0.25 s and the shot closes after 0.5 s of blocked view (`is_obstructed`). Only one line is checked, so an obstacle that touches just the edge of the picture is missed.

In the menu the game's camera is already outside. A scripted shot there would hide the `F7` view and need a collision test.

### Lucia and the native fallback

`jason_only = true` pauses encounters while playing as Lucia. With `false`, the driver's `_male` clips are never played on her (native pose only).

With `experimental_scripted_anim = false` or missing dictionaries, the native seated pose is used with `SET_SCRIPTED_ANIM_SEAT_OFFSET` for the rhythm. The timer, recovery and voices work as usual, and the reason is logged once.

## Police and witnesses

Police means the vehicles `brigade`, `crake`, `polmav` and `riot` plus 90 foot models (`police_ped_models` adds more). They only count if they can see the car, and stay "close" for 2.5 s afterwards, both for tension and for choosing a place. Officers on foot must also be standing (dead/knocked-out officers on the ground are excluded like civilian witnesses) and face the car (horizontal cone of ±75°, forward vector read at `+0x50` as in `GET_ENTITY_FORWARD_VECTOR`) or be within 4 m. `scan_spot` reads the ped pool and vehicle pool in a single pass each (`scan_nearby_peds_with_models`, `scan_nearby_vehicles_with_models`). `mode = off` removes the alerts from patrols and witnesses, but a place with a patrol is still refused. Tested in game with a police car (hidden, then visible) and an officer on foot. Police are filtered before the scan limit, so a crowd can't hide them.

Line of sight uses `HAS_ENTITY_CLEAR_LOS_TO_COORD` (`0x394591B3_F36240B7`), from the car to the witness's head. The flags aren't documented, so the mod keeps the combination that can see 3 m above the car and can't see 12 m below the ground (`(true, false)` in game). If none works, nothing is filtered. A witness within 4 m always counts.

If too many witnesses see the service for `witness_report_secs`, the police are called. The alert drops by 0.05/s outside a service. During one it rises at `witness_pace`, which is the old duration (`max(14 / 22 / 32 s, entry + 6.5 / 7 / 13.5 s + exit)`) divided by the current one. At 25 s, a service watched from start to end has the same result as before the longer loops: Deluxe (32 s then, 74.0 s now) brings the police, Quick and Standard (16.7 and 24.7 s then) don't, and several in a row do.

Patrol tension (`police_tension`, 4.5 s in view) hasn't changed, only the time you are exposed: ×2.3 for Quick and Deluxe, ×2.0 for Standard. Range is 18 m, or 26 m for a convertible (`IS_VEHICLE_A_CONVERTIBLE`). No native was found that says whether the roof is open.

## Money and reputation

### Taking money back

There is no time limit as long as the game keeps her character. He finds the money either by searching her body with the game's looting (`_FIND_ENTITY_LOOTING_PED` `0x3197B0F7_10D26128` says he is searching her, `_IS_ENTITY_FULLY_LOOTED` `0xFD17A8A9_721BE166` that he has finished; both tested in game, log `loot: he searches her body`) or by robbing her alive at gunpoint ("Voler") within 10 m (detected via intimidation + wallet gain, with a 4 s grace window). If the body-loot natives are missing, standing within 1.6 m on foot is enough. The money is paid through the game's credit function (`+0x011F_C930`, prologue checked). Without it there is no loot, because `SET_PED_MONEY` can crash the game.

### When she steals

If the debit worked, she stays long enough to put the money in her right pocket, then leaves as usual: back to her spot if it is within 35 m, otherwise she walks off.

The clip is `front_0` from `gameplay@interaction_ped@handover@robbery@catch@unarmed@rh@pocket`, in the game's `anim.rpf` (2.8 s, like its `@lh@` twin). It plays for 1.6 s from phase 0.15, skipping the start where the hand catches something in the air (hand path computed on the `ambient_femalebody` skeleton). If the clip is missing or not loaded within 1.5 s, or she is still moving, she leaves without the gesture.

For 0.8 s of it, a few folded $10 bills (`prop_am_cs_cash_folded_01a`, `0xDBFB63BD2BFF9B7C`) are attached to her right hand between thumb and index (`NOTES_AT`, worked out from her fingers during the clip). They use the `SKEL_R_Hand` bone; on `PH_R_Hand` they were once seen floating near the wrist. They are deleted afterwards, or as soon as the gesture is interrupted.

He swears once (`generic_curse_med`, 5 files for Jason, 5 for Lucia) 5 s after the theft or as soon as nobody is talking, at 12 s at the latest. If she is dead, gone or in danger there is neither gesture nor line. He also stays quiet if another encounter has started. Log: `theft gesture done (playing=…)` or `theft gesture skipped (loaded=…)`.

Tested in game on 26 Dec 2026: theft, gesture, bills staying in her hand even while walking (`0.086 m` from the hand bone) and removed at the pocket, line, return, and a gesture cut short by her death.

`pickpocket_chance` follows the district like muggings: full value (`low`), half (`nightlife`), never (`vip`), and never against a regular.

### Reputation per district

Rank, discount, refusal, greeting and immunity from theft belong to the district she spawned in, wherever the car is parked. Money taken back from her later counts there too.

Sections are `[jason:<district>]` and `[lucia:<district>]`, written at the first event in that district. Custom zones use their `name`, or their `<id>` if they have none. Renaming a zone restarts it from the starting value, and two zones with the same name share their reputation. `[jason]` and `[lucia]`, the only sections in older versions, give the starting value of any district without its own section, including ones added later. The lasting bonus (`recharge_base`) follows the character's best rank, starting value included.

A bad reputation recovers by one point per in-game minute, in every district and in the starting value.

Tested in game on 26 Dec 2026: separate tracking per district and character, `banned=true`, and recovery from −30 to −29 in 1 min. Not tested in game: custom zones, migration of an old file, `recharge_base` over several districts.

### What counts

| Event | Points |
|---|---|
| Paid service | +2 |
| Kind goodbye | +2 |
| Mistreatment | -8 |
| Killing her, or taking money back from her body | -30 (once per woman) |

A killing always brings him down to -30 or lower, even as a very good customer. At -30 he is banned from the district until he is back to -15 (`banned = 1` in the file; a file without that line can still be read).

Mistreatment means a drawn weapon, rough or dangerous driving, leaving during the service, or a hit from him or his car. It is counted once per encounter, even if she is also hit while leaving. Outside an encounter, a woman who is waiting or leaving counts too (-8, once per woman): a hit from him or his car, or a drawn weapon when she raises her hands, unless he is facing a mugger (`tick_wrongs`).

It doesn't count when:

- someone else hit her
- the game already had her marked as hurt by him before the encounter (the flag doesn't clear)
- she is an accomplice
- a mugger is there (weapon, driving or leaving)
- he is only fighting someone else with his fists
- the car slides during the service, or someone runs into it while it is stopped

Taking back money a thief took from him isn't counted as stealing. Killing her always costs 30, even after the encounter. There is no kind goodbye (neither +2 nor -8) after sarcasm, a payment he couldn't make, or when she left out of impatience.

Tested in game on 26 Dec 2026: payments, kind goodbye, taking money back from a thief without penalty, −8 for a hit and for a weapon with hands up outside an encounter, −30 for a killing, no loss during a mugging. Refusal after a ban and the return at −15 haven't been tested in game.

## Muggings

### Who comes

There are five adult male models (`MUGGER_MODELS`), all present in the game's character definitions (`metapeds.zmt`). Three times out of four one man comes alone, otherwise two with different models. With two, the first waits until the second has been created and they attack together. If one can't be created or placed, the other comes alone.

They arrive 5 to 12 s after the car stops in the quiet place. The countdown stops during a service and resumes in the menu or the talk. The mugging is dropped if the encounter ends or the car leaves first. Each man gives up beyond 60 m, and all of them after 45 s. They are handed back to the game when the encounter ends, even while being created.

The first man is bare-handed (50%), has a knife (30%, `0xBB98E9A9`) or a pistol (20%, `0x63701876`). He comes to beat the player up (65%) or take the car (35%). The second is always bare-handed. He fights, unless they are stealing the car together. The second man and the accomplice join the first one's relationship group (`take_side_of`) so they don't hit each other, and get their own back afterwards.

Tested in game: all five models, attacks by one and two men, bare hands, knife (and when it comes out), pistol and theft. Log: `ambush: mugger attacks (muggers=…, weapon=…, steals=…, accomplice=…)`, `ambush: his weapon is out`.

### What she does

She only gets scared once a man has been within 3 m of the car for 1 s (`NOTICE_SECS`), or within 6 m for 4 s. If her door is blocked, she waits until the player has left the wheel and no thief is getting in there, then gets out on that side (`keeps_her_in`). She never pushes the player out. Once she is outside and running, her reactions stay blocked until she is 12 m from the car, for 10 s at most (`runs_from`). Any earlier and the game makes her take the empty car.

### Beating the player

A man who only comes to fight goes to the driver's door like a thief, whatever his weapon and by the same rules. He pulls the player out with the same order, then fights as soon as the player is no longer in the driver's seat, and leaves the car alone (`beats`, log `the player is out, he fights`). Before this, a bare-handed mugger stopped 3 to 5 m away and did nothing while the player stayed at the wheel.

An accomplice stays seated until then. `CLEAR_PED_TASKS_IMMEDIATELY` now stops his entry before he sits down at the wheel (fixed and tested in game on 26 Dec 2026).

If nobody can get the player out because the door is blocked, and he stays at the wheel for 10 s, they leave and the accomplice runs (`ambush: he stays in the car, they leave`, seen in game).

### Stealing the car (`Theft` in `events.rs`)

The thief appears behind the car on the driver's side, like any first mugger. The second man uses the passenger side, as does the first if the driver's door is blocked. Nobody appears behind a wall (checked with a ray between him and the car). He runs to the driver's door the way she walks to the window (`walk.rs`).

The order to take the wheel is only given within 1.25 m of that door, on the left side, with option `0x201`. In the game's scripts, 512 always goes with left seats and 1024 with right ones, and the same script tests the door with `IS_ENTRY_POINT_FOR_SEAT_CLEAR(ped, vehicle, seat, 1, 1 for left or 0 for right)`. If the driver's door is already blocked when he is due to appear, he only comes to fight.

He gives up on the car and fights, with a single order, if:

- the door is blocked for 1 s (4 s if he is still more than 3 m away, since without a path he would just stand there)
- he isn't at the wheel after 20 s
- the car is gone or no longer drives
- he ends up on the passenger side before reaching the wheel (he never climbs over her)

Once at the wheel, he only drives off when the passenger seat is empty and she is detached from the car. During the menu scene the seat reads as free, hence the second check. If she is still aboard after 4 s (8 s when two men steal the car), he gets out and fights. If he leaves the car after driving off, alive and still tracked, he fights as well.

If the driver's door is blocked but nobody is at the wheel or in the passenger seat, he gets in on the other side and slides over (`OtherSide`, `GetsInThere`, `ToTheWheel`). He never does that towards someone seated, because the order would throw them out.

Before the order, the log lists who is in each seat: `ambush: at the driver's door, seats from -1=[…] (player=…, client=…, inside=…, attached=…)`, then `ambush: the car is stolen` or `ambush: the thief gives the car up: …`.

Seen in game on 25 Dec 2026: theft of a locked car with and without an accomplice, always through the driver's door, with the client or accomplice out before it drove off; pistol in hand without interrupting the entry; a thief who left the car and came back to fight; no attempt when the door was against a wall. Giving up after 8 s (`she is still aboard`) was seen on 26 Dec 2026. Not tested in game: giving up after 20 s, and an accomplice who was already hitting the player when the car leaves.

### Two thieves (`Mate` in `events.rs`)

While the first man pulls the player out, the second runs to the passenger door, pulls her out and takes her seat (`TASK_ENTER_VEHICLE`, seat 0, option `0x401`, 1024 being for right-hand seats). Then they drive off together. There are never two thieves when she is an accomplice.

The second man always comes from `PASSENGER_JACKERS` (`m01` `criminalinnercity` and `m05` `criminalrural`). `m02`, `m03` and `m04` will pull the player out of seat `-1` and get into an empty seat `0`, but refuse to pull a civilian passenger out of seat `0`.

She is scared but stays put while he is within 10 m of the car (`pulls_her_out`, `pulled_out` in the snapshot), then runs once outside. He waits until the menu scene has released her. A seated passenger returns `IS_ENTITY_ATTACHED_TO_ENTITY == true`, so that flag is only checked when seat `0` is empty.

If the passenger door is blocked, he waits behind the car. Once she has gone, the first man slides from the wheel to the passenger seat (`TASK_SHUFFLE_TO_NEXT_VEHICLE_SEAT`, `SlidesOver`) and the second gets in through the driver's door and drives. If the first hasn't moved over within 4 s, he leaves without him. The first never waits for a partner more than 10 m from the car.

If she is still aboard 4 s after the wheel was taken, she can get out on her own. At 8 s the thief abandons the car if she is still there, or leaves without his partner if the seat is empty. The second man fights if the theft fails, if the first dies, if he ends up on the driver's side, or after 20 s. Log: `ambush: the second thief takes her seat (pulls her out=…)`, `ambush: the second thief fights: …`.

Tested in game on 26 Dec 2026 with a test DLL that forces the draw:

- the normal case three times (menu open, doors locked, with pistol, knife and bare hands)
- an accomplice, with the car unlocked and locked
- driver's door blocked, passenger door blocked
- the player driving off, or getting out first
- first thief killed, second killed, player killed

One limit showed up: if both doors are blocked or occupied during `FleeingAbort`, she may still be seated when she is released. In the normal DLL this variant is about 9% of muggings and also came up cleanly on the random draw (`muggers=2, steals=true, pulls her out=true`, car stolen cleanly while she fled on foot). The other mugging cases were checked again with the normal DLL.

### Accomplice

When a mugging is planned, she is an accomplice with probability `accomplice_chance` (`[risks]`, optional, 0.25 by default, 0 turns it off), multiplied by 1.4 (`low`), 0.6 (`nightlife`) or 0 (`vip`) and capped at 1. That gives 35%, 15% and 0% by default. Never against a regular of the district (`accomplice_odds`).

She sits there without fear or comment while the player is in his car, even if he draws a weapon, where an ordinary woman would run. If he drives off (more than 3 m/s), she gets out as soon as she can and runs.

If the men came to fight, she gets out once the player is outside and hits him with her fists, as one more mugger. Defending himself against her isn't mistreatment, and her money can't be taken from her body.

During a car theft she keeps her seat and leaves with the thief, who always comes alone in that case (`she_rides`). If the theft fails, or the thief gets out or dies, she slides over and drives off alone if the wheel is free (`solo_driver` is tracked by `thief_drives`; 4 s at most, and she waits for the thief to get out). If the wheel is taken, his body is on it or the car is wrecked (including during `DrivesOff` / `SlidesOver`), both leave the car and she walks away without hitting anyone (`ambush: the theft is off, she leaves alone`, then `she drives off alone` or `the wheel is not for her, she leaves on foot`), and dropped accomplices are handed back to `released` via `drain_dropped_accomplices()`. Police patrol tension and witness alert do not build up while she is an accomplice.

When the men are dead or gone, the player is more than 60 m away, the 45 s are up or the mod is paused, she runs (unless `player.is_valid()` is dead) and becomes a normal character of the game again. Starting a service makes her an ordinary client again. Log: `ambush: she is with them`, `ambush: she hits him too`.

Seen in game: she stays seated when he draws a weapon, gets out and hits him once he is outside, and the theft cases listed above. The rest hasn't been tested in game.

### Voices during a mugging

The accomplice keeps her pack voice and speaks through the usual system (lips, distance). She says `fight` when she gets out (nothing if she only gets out to run during a theft), then `shout_threaten_ped` or `generic_curse_high` during the fight. 21 takes that talk to a client are left out here (`NOT_AT_A_MUGGING`).

`won_dispute` plays once when he is more than 15 m from her, or when he dies, provided she has already spoken, is alive and within 25 m. It starts as soon as no mugger is speaking, 3 s after the death at most. It is the only thing that keeps going while the mod is paused, without lip movement.

She says one line every 5 s at most, never while someone is talking or while the game makes a mugger talk (`IS_ANY_SPEECH_PLAYING`). She goes quiet when she gives up, dies or the mod stops. The mod doesn't make the mugger speak.

When the player dies, the game's sound lasts for about 5 s, then cuts out (measured once). That time the mugger was talking and she stayed silent. She now waits until he has finished, and `won_dispute` was found in the recorded sound right after the death in one test.

## Voices

### The right line at the right time

All her lines go through `her_clip` and `fits` in `src/dialogues.rs`. As soon as a danger concerns her (weapon pointed at her, hands up, fleeing, hit, gunfire, explosion, animal), her calm line is cut and the next ones are cancelled. Only fear, threats, pain or a fitting insult get through (`DANGER_CONTEXTS` excludes `call_cops_threat`, `bump`, `generic_insult_med`, `generic_insult_high`, `shout_insult` and `generic_curse_med`). Calm lines Jason is saying to her (both pack clips and native speech) and queued `DuoChatResp` replies are cut too, while lines where he warns her, apologizes or calms her down stay. `police_hush` also silences witness and main-road chatter, and `take_police_warning()` is never consumed while someone else holds the floor or during voice cooldown. `StreetBrain::pick_line` suppresses `shocking` remarks and `unanswered_hail` while tense or released, and clears pending `follow_up` under tension. Player lines are validated via `IS_AMBIENT_SPEECH_PLAYING` (`0x66F840526F8D374B`) with `SPEECH_PARAMS_AMBIENT`. She is calm again 8 s after the reaction ends, and the reaction itself is kept for 8 s.

### After release

When she has fled, left or been sent away, `STOP_PED_SPEAKING` (speech) and `DISABLE_PED_PAIN_AUDIO` (cries of pain, which the first one lets through, measured) stay on until she disappears.

From then on the mod only follows her voice. She still reacts with her pack voice to a hit, a weapon, gunfire, an explosion or being bumped by the player, with the same delays. Her movements and disappearance are up to the game. At most four women are followed this way, and they are forgotten when dead, deleted or more than 60 m away. Every new hit counts (damage flag, then a loss of 10 health or more at once; bleeding takes 5 to 8 per second, measured). Her voice bank stays reserved. The same rule applies to a woman walking back to her spot who can't be called yet.

### Cries of pain and death

The original game has none specific to these characters. They come from its shared `pain_female_normal_*` banks, one per voice and always the same one (edit `CRY_BANKS` in `src/voice_pack.rs`).

| Health lost (out of 150) | What you hear |
|---|---|
| 30 or less | her own voice (`Assaulted`), no cry |
| 31 to 49 | `pain_medium_generic` |
| 50 or more | `pain_high_generic` |
| Death | `death_low_generic`, `death_high_short` or `death_gargle`, once |

A punch takes 20 or 30 (measured 4 times), a pistol bullet 46 or 102 (measured). The thresholds (`HURT_LOSS = 31`, `SEVERE_LOSS = 50` in `src/dialogues.rs`) were chosen from those numbers. The original game's thresholds were not found.

No line plays during a cry or for 3 s after it (`CRY_HUSH_SECS`, the delay of her urgent reactions), but a new cry doesn't wait, and forced urgent aborts for an unrelated NPC are not silenced by another ped's cry (`cry_hush_ped`; `finish_line` also ticks `cry_hush_secs` down so pending turns never stall). The level matches her loud lines (−12.6 to −14.6 dBFS against −12.8 to −14.8), so there is no separate gain. If the folder is missing, an error is logged and she stays silent on those hits.

### Distance and level

Full volume up to 2.5 m, then a gentle falloff (0.63 at 5 m, 0.36 at 10 m), silent at 30 m, and up to 15% less behind the camera. The same rule applies to the player's character, who used to be at full volume all the time and never muffled. In a closed car seen from outside both voices are muffled. One open or broken front window is enough to avoid it.

The median spoken level is −16.5 dBFS for the women's banks and −17.7 dBFS for Jason and Lucia, 1.2 dB apart. The women's banks are within −1.1 and +1.0 dB of their median. `REFERENCE_GAIN_SCALE = 0.68` should stay as it is, with no gain per bank.

### Lip sync

`[voices] lip_sync` is on by default even when it is missing from the `.ini`. `PLAY_FACIAL_ANIM` (`0x5363FF121E19A357`) plays one of the game's face clips while its data in memory is replaced with the data for the line. It works standing, at the window and seated, without breaking her pose. The clip is found by its exact header and given back 1 s after the line, even if the mod is paused. If it can't be found, the mod looks 5 times, less and less often, then stops. When in doubt, the face stays as the pose has it.

The clip lasts 5 s. For a longer line (up to 7.8 s), its data is rewritten after 4.5 s with the rest of the line and the clip is started again. The frames still on screen are left alone, so the mouth doesn't jump (filmed in game, standing). Lip movement stops when the voice is cut. `lips.bin` covers 2,199 entries including all 116 `pain_female_normal_*` cry and death files (30 fps RMS-envelope tracks, verified opening the mouth in game on 28 Dec 2026). Jason's and Lucia's entries were removed from `lips.bin` because their native `PLAY_PED_AMBIENT_SPEECH_NATIVE` call drives native game lip sync directly. No game file is modified.

### Vibration

`[ambience] pad_rumble = true` is the default, even when missing from the `.ini`. The values are the original ones. Oral service: 0.2 s at 84 out of 255 on each movement. End of a service: 4 s at 252, 4 s at 210, then 3 s at 168. During the other two services the suspension already shakes the controller, so nothing is added.

The mod asks for vibration again every frame in chunks of 0.15 s. A long request is lost as soon as the car shakes the controller, and would keep going during a pause. Measured with a virtual controller, not tried on a real one.

## Reactions by moment

"Pedestrian" means the game decides. "Mod" means the mod does. The Leaving column doesn't apply to an accomplice, who carries on with what she is doing.

| Situation | Waiting, going back | Approach, window | Getting in | Drive, menu, talk | Service | Leaving |
|---|---|---|---|---|---|---|
| Horn, car stopping near her | mod: a client, she comes over | approach: ignored, she is already coming; window: mod, it means yes | ignored | ignored | ignored | ignored |
| Scream, alarm, fender bender | pedestrian, plus a remark (one per 30 s at most) | mod: a remark, she stays | ignored, she gets in | mod: a remark | ignored, she is busy | ignored, she is already leaving |
| Drawn weapon | pedestrian; if the player is in a car, she just refuses | mod: she walks away | mod: same | mod: she gets out and walks away | mod: same | mod: she walks away without a goodbye |
| Gunfire within 25 m, explosion | pedestrian | mod: she runs | mod: same | mod: she gets out and runs | mod: same | mod: she runs |
| Gunfire from 25 to 45 m | pedestrian | mod: she walks away | mod: same | mod: she gets out and walks away | mod: same | ignored |
| She is hit | pedestrian | mod: she cries out and runs | mod: same | mod: she gets out and runs | mod: same | mod: she runs |
| Dangerous animal | pedestrian | mod: she runs | mod: she runs | ignored, she is safer seated | ignored, same | ignored |

When she is leaving but still in the car, she gets out in a hurry and runs without a goodbye if the car is upside down, wrecked or being towed, if he is wanted, or if the car goes faster than 3.5 m/s. If she is hit while walking away, she cries out and runs.

Her events stay blocked during an encounter, because they would interrupt her walk to the window and her seated animations. She gets them back as soon as she leaves or flees.

## Street tests, 22 Dec 2026

Run at night with default hours and shocking events. With `debug_log = true`, `street-services.log` gives the cause of every flight and the voice mix (`voice mix`, every 0.5 s).

| Situation | Result in game |
|---|---|
| 45 s of nothing, then driving past at 9 m/s | nobody runs |
| Horn at 16 m, stopping beside her | nobody runs, she comes over |
| Player fires 12 m from his car (women at 35-45 m) | all run, 31 m in 8 s |
| Hit, or knocked down at 5 m/s | only she runs |
| Hit during the approach or at the window | encounter dropped, she runs, one line only |
| Explosion near a waiting woman | she runs, silent beyond 25 m |
| Calm or charging boar; attacking alligator | stays (8 of 8); runs 3 times out of 4, the game's decision |
| On foot, unarmed at 5 m | she looks at the player, doesn't run |
| On foot, weapon drawn at 17 m, then 8 m | stays at 17 m, runs at 8 m |
| Going back to the sidewalk, armed player at 38 m, then 15 m | carries on, then runs |
| Thunderstorm (`AM_Thunder_Storm`), then 06:00 | they leave one by one |
| Pause menu during a line | voice cut, not resumed after 5 s |
| Character switch with her on board | encounter stopped, then a full service with Lucia |
| Character switch in the middle of a line (23 Dec) | voice cut in about 0.1 s, 3 out of 3 |
| Player aims at her on her way back (23 Dec) | hands up 4 out of 4, then the game makes her run |
| Camera rotation | radians: −169.7° read, −169.8° actual |

### Recorded voices, 22 and 23 Dec 2026

The game's sound was recorded and each of the mod's lines looked up in the recording.

| What the player does | At her spot | During the encounter | After release |
|---|---|---|---|
| Hit (15 points) | `generic_curse_high`, `fight` | `generic_curse_high` | `generic_curse_high`, then `fight` |
| Bump | `bump`, then `generic_insult_med` | getting out of the car ends the encounter first, then `bump` | `bump` |
| Weapon pointed (`gun_cool` since removed) | `gun_beg`, `generic_frightened_high` | `gun_cool`, `generic_frightened_high` | `gun_cool`, `gun_beg` |
| Gunfire nearby | `generic_shocked_high`, `phone_surprise_gunfire` | `generic_shocked_high`, `generic_frightened_high` | `generic_shocked_high`, `generic_frightened_high` |
| Car impact (2 to 6 points) | `generic_curse_high` | `fight` | `fight_run` |
| Bullet, 36 points | `pain_medium_generic` | `pain_medium_generic` | `pain_medium_generic` |
| Bullet, 101 points | `pain_high_generic` | `pain_high_generic` | `pain_high_generic` |
| Death | `death_high_short`, `death_gargle` | `death_high_short` | `death_gargle` |

The cry comes 0.6 s after the order to fire, with no line in the 3 s that follow. If another woman is already talking, the cry still starts at once (0.02 s, 4 tries). It only waits for one of Jason's lines to end (0.6 to 0.9 s, 4 tries).

Still to be checked by ear or by hand:

1. Turning the camera during a line: the voice should change ears without a crackle.
2. Raising and lowering the window, or switching to `F7`, during a line: the log shows the muffling following, but does it jump audibly?
3. Whether the cries suit each voice, and whether they are loud enough.
4. Vibration on a real controller.

## Acoustics, measured 24 Dec 2026

The game itself is the reference. For the test, a temporary archive replaced some of Jason's lines with a frequency sweep and fixed tones, which the game's engine played through a female pedestrian. The mod then played the same sounds in the same places with its real code. The output was recorded, 2 tries per case.

Loss in dB compared with the same voice with nothing in the way, by frequency band (Hz):

| Case | | 125 | 250 | 500 | 1 k | 2 k | 4 k | 8 k |
|---|---|---|---|---|---|---|---|---|
| She is in a closed garage, camera outside | game | −2.3 | −2.8 | −5.5 | −12.6 | −20 | −24 | −25.5 |
| | mod | −3.3 | −3.5 | −5.3 | −11.2 | −20.6 | −25.7 | −25.4 |
| Camera in the garage, she is outside | game | −7.5 | −8.5 | −11 | −18 | −25.5 | −28.5 | −28.5 |
| | mod | −9.8 | −10 | −11.5 | −17.3 | −27 | −31 | −31 |

Echo, in dB relative to the direct sound (from 8 ms to 1 s):

| Place | | 125 | 250 | 500 | 1 k | 2 k | 4 k | 8 k | Length (RT60) |
|---|---|---|---|---|---|---|---|---|---|
| Hall, 43 × 28 × 15 m | game | −12 | −11.2 | −12.1 | −15 | −20 | −17 | −15 | |
| Stairwell | game | −10 | −10.4 | −10 | −11 | −18 | −15 | −13 | 0.45 s |
| Room (all interiors) | mod | −6.8 | −9.7 | −10 | −11.8 | −13.5 | −14.7 | −15.3 | 0.55 s |
| Road tunnel | mod | −7.3 | −9.6 | −10.3 | −12 | −13.7 | −15 | −15.5 | 1.23 s |

A road tunnel in the game: −8 to −11 up to 1 kHz, −16 above, 1.2 to 2 s, with traffic noise in the measurement.

| Other case | Game | Mod |
|---|---|---|
| Street, 2 m | reference | same as before |
| Highs at 8 kHz relative to the rest, 10 m then 20 m | −2.4 and −6.6 dB | −2.9 and −5.8 dB |
| Corner or back of a building, outside | 0 up to 4 kHz, −3 to −6 dB at 8 kHz | wall at 16% |
| Next room in the same interior | no loss | no loss |
| Bridge, covered parking, street between towers, beach | no echo | no echo |
| Camera moving from one side of a wall to the other | 0.45 s to close, 0.6 s to open | about 0.5 s |
| Listener in the closed car, she is outside | no muffling | no muffling |

Left/right difference between the two ears, in dB, by angle between the camera axis and her:

| Angle | 0° | 15° | 30° | 45° | 60° | 135° | 150° | 165° | 180° |
|---|---|---|---|---|---|---|---|---|---|
| game, 5 m | 0.1 | 4.4 | 11.6 | 29 | 49 | 21 | 10.8 | 4.6 | 0.2 |
| mod, 5 m | 0.1 | 4.7 | 11.8 | 41 or more | 44 or more | 39 | 11.2 | 4.6 | 0.1 |

Being close changes nothing in the game: 44 dB at 90° from 0.2 m on, 14 dB at 30° and 0.8 m (mod: 47 dB or more, 15 dB). A passenger heard from the driver's seat is at 34 to 35 dB in the game and 45 to 50 in the mod.

With an open door and a wall between her and the camera, the voice in the game loses nothing and comes from the edge of the opening on the shortest path. Angle between her and the place her voice comes from, worked out from the recorded left/right difference:

| Case | Game | Mod |
|---|---|---|
| Café, she is inside, camera on the sidewalk at 7.2 m | 34° | 36° |
| Same café, she is on the sidewalk, camera inside | 17° (1 try) | 18° |
| Same café, she is inside, camera on the other side of the door | 11° (1 try) | 12° |
| Same café, 3 m through the wall, 6 m through the door | 45° or more | 45° or more |
| Garage and its back room | 24° | 22° |
| Same garage, closer to the door | 43° | 39° |
| Same garage, the other way round | 0° | 0° |
| Corner of a building, outside | 0°, the voice doesn't come from the corner | 0° |
| Closed door, garage and hall | (garage) muffled, comes from her | muffled, comes from her |

### How the mod does it

The rules are in `src/acoustics.rs` and the rendering in `src/voice_stream.rs`.

- It checks every 0.2 s, only while she is speaking. If the camera can see her head there is no wall. Otherwise four rays 0.8 m around her head give the hidden share.
- Those rays only hit the scenery (flag 1). A pole, a pedestrian or a car doesn't count.
- The wall counts in full if `GET_INTERIOR_FROM_ENTITY` and `GET_INTERIOR_FROM_PRIMARY_VIEW` differ, not at all in the same interior, and 16% otherwise or if one of the two functions is missing.
- If she is hidden and in a different interior from the camera, or a different room from Jason, 72 rays of 15 m around her head or the camera, in turn, look for the edges of an opening. The shortest path with a single turn gives the door. Her voice then comes from there, with no wall, at the length of that path. If nothing is found, it is a wall.
- These rays also stop on objects (flags 1 and 16), closed doors included.
- Her voice moves from her to the door, and back, in 0.45 s.
- Left/right (`side`): entirely on one side from 45°, in front and behind, at any distance. The difference is 20·log10(tan(45° + angle)). The angle is taken from the `SKEL_Head` bone, since her coordinates are the car's when she is seated. Total volume doesn't change. Jason, Lucia and `acoustics = false` keep the old mix (`Listener::mix`).
- Tunnel: at least 7 sides out of 8 closed within 50 m, and a roof between 4.5 and 12 m above her head (covered parking measured 2.3 and 3.8 m, a tunnel 6.4 to 7.3 m).
- Measured cost: 3 to 5 µs per frame on average, 240 µs at most; 16.79 ms per frame with it, 16.80 ms without. Looking for a door takes about 0.1 ms per frame on average and 1.1 to 2.1 ms at most on one frame, 5 times a second; 16.76 ms per frame with it, 16.73 and 16.79 ms without.

### Known differences from the game

- Path with two or more turns, or something at head height on the way (she is against part of the café front): the game loses nothing, the mod muffles.
- Double door with only one side open (shop): closed for the game, open for the mod.
- She is in the café, camera outside and the door straight ahead: no echo in the game, echo in the mod.
- Seen through a shop window or glass door: the game muffles, the mod doesn't.
- Shops full of furniture (9% of the game's rooms, from its data): the mod's echo is too strong.
- Stairwell or room without an interior ID: echo in the game, none in the mod.
- A woman teleported into an interior that isn't loaded isn't recognized as being inside. She is if she is placed there or walks in once it is loaded.
