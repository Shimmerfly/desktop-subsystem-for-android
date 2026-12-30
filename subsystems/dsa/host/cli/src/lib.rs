//! `dsa`, the command line client of the local API.
//!
//! ```text
//! dsa status [--no-start | --watch]
//! dsa start [--wait]
//! dsa stop [--wait]
//! dsa freeze
//! dsa update [--wait]
//! dsa launch <package> [--wait-first-frame]
//! dsa tap <package> <x> <y> [--touch | --button primary|secondary|middle] [--hold <ms>]
//!     [--window]
//! dsa drag <package> <path>... [--ms <ms>] [--window]
//! dsa move <package> <x> <y> [--window]
//! dsa scroll <package> <x> <y> <dx> <dy> [--window]
//! dsa text <package> <text>
//! dsa tree <package> [<action> <node> [<value>]]
//! dsa screenshot <package> -o <file.png> [--window-size]
//! dsa mcp --app <package>...
//! dsa stop-app <package>
//! dsa install <file.apk> [--progress]
//! dsa apk-info <file.apk>
//! dsa open <file>
//! dsa share <file>
//! dsa tasks
//! dsa settings [set <name> <value>]
//! dsa settings device | set device.<field> <value> | reset device[.<field>]
//! dsa memory [--watch | snapshot -o <file.zip>]
//! dsa gpus
//! dsa widgets [list [--by-app] [--if-running] | previews <provider>... [--if-running] |
//!     add <provider> | remove <id> | watch]
//! dsa apps [list [--if-running] | info <package> | uninstall <package> | settings [<package>] |
//!     run-as-arm <package> on|off [--erase-data] | root <package> off|ask|remember]
//! dsa background [list | open <package> | stop <package>]
//! dsa app-window [<package> [--fixed-size on|off] [--start-size <width>x<height>|auto]
//!     [--dpi-scaling app|system|system-forced|auto] [--below-title-bar on|off]
//!     [--title-bar-contract on|off] [--keep-focus on|off] | <package> reset]
//! dsa games [list | keep-focus on|off <package>... | select-all | add <package>... |
//!     remove <package>... | addable | watch]
//! dsa gamepads [list | watch | android <key> on|off | rumble <key>]
//! dsa keymap [list | show <package> | on|off <package> | delete <package> |
//!     export <package> <file> | import <file> | look | design <design> |
//!     design <package> <design>|default | hints on|off | effects on|off]
//! dsa key <package> <key>... [--hold <ms>]
//! dsa logcat [-d] [-b <buffers>] [<tag>[:<priority>] ...]
//! dsa shell [--android <version>] [-- <command> [<arg>...]]
//! dsa path [-u | -w] <path>
//! dsa logs collect -o <file.zip>
//! dsa arm-translation [status | install <folder> | fetch google [--yes] | remove | use-default]
//! dsa gapps [status | install [--progress] | remove]
//! dsa drm widevine [status | install [--yes] | remove]
//! dsa first-setup [status | downloads <choice>... | apply <choice>... | close]
//! dsa reset-data --yes
//! dsa backup [status | on | off [--delete-backups] | now | restore | key show |
//!             key import <recovery key> | key export <file> |
//!             key restore <file> <recovery key>]
//! dsa virtualization [plan <cause>... [--lang <tag>] | fix <cause>...|all]
//! ```
//!
//! `dsa virtualization plan` says what [Fix and restart] in the settings apps changes for the
//! causes named, as `virtualization_fixes` in `dsa status --json` names them
//! (`hypervisor_platform_feature_off`, `hypervisor_launch_off`), and with `--json` prints every text it
//! shows in the language `--lang` names. `dsa virtualization fix`, run as an administrator,
//! turns on the causes named that it reads as off now, and only those: Windows' feature
//! Windows Hypervisor Platform, and the running boot entry's `hypervisorlaunchtype` set to Auto.
//! Neither takes effect before the computer restarts, and neither command restarts it. The
//! exit code says how it went: 0 changed, 20 nothing needed changing, 21 partly changed, 22
//! failed, 23 not run as an administrator, 24 nothing to change on this system. The causes the
//! service could not read, and the firmware's virtualization, are never changed.
//!
//! Backup is off until the user turns it on with `dsa backup on` (or in the settings app): it
//! keeps a second copy of the apps' user data on this computer, which is the user's to choose.
//! Until then no backup runs, and neither the backup folder nor its key is made.
//! `dsa backup off` stops it: Android stops backing up to the host, and the backups made so
//! far stay for a later restore; `dsa backup off --delete-backups` removes them and their key
//! as well.
//!
//! `dsa backup status` (or `dsa backup`) says whether backup is on and where it stands: its
//! folder (`DSA Backup` in the user's home folder), when an app was last backed up, how many
//! apps it holds, and what went wrong last. `dsa backup now` has Android back up every app at
//! once. `dsa backup restore` installs the apps of the backup that Android does not have and
//! restores every app's data, as after `dsa reset-data` or on another computer; both start
//! Android when it is not running. The folder is encrypted with a key the computer's credential
//! store keeps. `dsa backup key show` prints its recovery key, to write down; on another
//! computer, or for another user, `dsa backup key import <recovery key>` lets that folder be
//! read there. `dsa backup key export <file>` writes Android's KeyMint root key to a file,
//! encrypted under the backup key, and `dsa backup key restore <file> <recovery key>` takes it on
//! another computer, where the TPM that sealed it is not, while Android is stopped. Portable
//! mode moves the keys with them.
//! read there. With `--json` they print the report's fields (`recovery_key` for `key show`).
//! `dsa backup status` also says how the root key of Android's KeyMint is sealed on this
//! computer (the TPM, the Secure Enclave, or the credential store where there is none), as
//! `dsa status` does.
//! `dsa backup status` also says how the root key of Android's KeyMint is sealed on this
//! computer (the TPM, the Secure Enclave, or the credential store where there is none), as
//! `dsa status` does.
//!
//! `dsa app-window` lists the user's window settings for each app that has any; with a package
//! it shows that app's, and with `--fixed-size` or `--start-size` changes them: a fixed-size
//! app's windows cannot be resized or maximized, and an app with a start size opens its windows
//! at that size, in Android's desktop dp (1/117.23 inch, 0.819 of a pixel at a scale of 100%).
//! `--dpi-scaling` says how the app follows its window to a monitor of another scale: `app`
//! gives it the new monitor's density and it
//! redraws (Android recreates the screen of an app that does not say it handles a change of
//! density, and restores its state, so it may redraw briefly), `system` keeps its
//! density and scales the window to the same physical size, and `system-forced` gives a
//! new density to any app without a restart (on an image whose Android cannot, it works as
//! `system`). `auto`, the default, is `system` for the apps on
//! DSA's built-in list of apps that break when their density changes while they run
//! (YouTube); for any other app it is `app` for an app that says it handles a change of
//! density and `system` for any other. Neither restarts the app.
//! `--fullscreen screen|window|default` says where the app's clear full screen request shows (a
//! video player's full screen button): on the whole screen, inside its window, or as the
//! `app-fullscreen` setting for every app says. `--immersive` says the same for the app hiding
//! both its bars alone (`app-immersive`).
//! `--below-title-bar on|off` starts the app below the title bar: its window gives up the
//! unified title bar, the app's content begins under the band and the band takes the app's own
//! bar color. It is for an app whose top bar is squeezed or hidden under the title bar, is off
//! by default, and counts from the next time a window of the app opens.
//! `--title-bar-contract on|off` lets the app draw in the title bar: its tasks are treated as if
//! the app had asked for a transparent caption bar background, so its top bar, such as a
//! browser's tab strip, moves up under the title bar and the empty space there drags the window.
//! It is on by default for the apps of the built-in list (Firefox and Chrome) and off for the
//! others, `--below-title-bar on` wins over it, and it counts from the next time a window of the
//! app opens.
//! `--keep-focus on|off` keeps the app's focus while another app's window has it: while its
//! window is visible, Android does not tell the app that it lost the focus, so a game that
//! pauses when it loses the focus keeps running while the user works in another app's window.
//! Keys and text still go only to the window that has the focus. Off by default.
//! `--top-edge-reveal on|off|default` says whether the pointer at the top edge of the screen
//! brings out the app's full screen title bar, or follows the `app-top-edge-reveal` setting for
//! every app (off unless the user turned it on). Alt pressed and released brings the bar out
//! either way.
//! `reset` puts the app back to the defaults. With `--json` it prints `apps`, each with `package`, `fixed_size`, `start_size`
//! (null for none, else `[width, height]`), `dpi_scaling`, `default_dpi_scaling` (what `auto`
//! is for that app: `system` for an app on the built-in list, else `auto`, its own way),
//! `fullscreen`, `immersive`, `below_title_bar`, `title_bar_contract`, `keep_focus` and
//! `top_edge_reveal` (`default`, `on` or `off`),
//! `system_forced_available`, whether `system-forced` does what it says,
//! `system_scaled_by_default`, the packages whose `auto` is `system`,
//! `below_title_bar_by_default`, the packages that start below the title bar unless the user
//! says otherwise (none for now), `title_bar_contract_by_default`, the packages that draw in the
//! title bar unless the user says otherwise (Firefox and Chrome), and `defaults`,
//! the `fullscreen` and `immersive` choices and the `top_edge_reveal` switch every app without
//! its own follows.
//!
//! `dsa games` lists the apps of the settings app's Games page: the installed games (the apps
//! whose Android category is game) and the apps the user added, games first, each with whether
//! it keeps its focus (`--keep-focus` above). An app with keep focus on counts as added.
//! `dsa games keep-focus on|off <package>...` turns it on or off for each app named, and
//! `dsa games select-all` turns it on for every app of the list, or off for every one when
//! every one is on already, as the page's Select all does. `dsa games add <package>...` puts
//! installed apps on the list, where they stay, across restarts of DSA, until
//! `dsa games remove <package>...` takes them off (it also turns their keep focus off); a game
//! cannot be taken off. `dsa games addable` lists the installed apps that are not on the list,
//! which the page's Add app offers. `dsa games watch` prints the list, then prints it again
//! each time the installed apps change it (an app installed or uninstalled), until it is
//! stopped. None of them starts Android: the list is the one the service keeps. With `--json`
//! they print `apps`, each with `package`, `label`, `game`, `added`, `removable`,
//! `keep_focus` and `icon_png` (base64).
//!
//! `dsa gamepads` and `dsa keymap` are the Games page's controllers and keyboard to touch maps,
//! and `dsa key` presses keys in an app's window as the keyboard would there, without moving
//! the desktop's focus ([`game_controls`]).
//!
//! It acts on the Android of the user who runs it: the service learns that user from the
//! operating system, so there is no option to name another one.
//!
//! `dsa launch` starts an app in a window of its own, named by its package (such as
//! `com.android.settings`). `dsa tasks` lists the app tasks Android shows as windows; with
//! `--json` it prints `tasks`, each with `task_id`, `package`, `label`, `width`, `height`, `display` and `focused`.
//!
//! `dsa launch --wait-first-frame` (Windows) waits until the app's new window has presented
//! its first frame and that frame has reached the screen, and prints how long each took from
//! the launch request, in milliseconds on the host clock. With `--json` it prints
//! `package`, `task_id`, `request_ms` (the launch request's answer), `first_frame_ms`
//! and `first_shown_ms` (null when the window's swapchain does not say when its frames are
//! shown). It counts only a window opened after the command started, so close the app's
//! window first.
//!
//! `dsa tap <package> <x> <y>` presses and releases the primary button at a point of the
//! app's task (its focused task, else its newest), in Android display pixels from the task's
//! top left corner. The press goes to Android through the local API, so it never moves the
//! mouse or reaches another window. While the input trace is on, the app's window is told of
//! the press first (Windows), so the trace has it and the window watches for its first
//! visible change. With `--json` it prints `task_id`, `x`, `y` and `traced`.
//!
//! `dsa install` installs an APK from this computer in Android, starting Android first when it
//! is not running, and says how it went: the app's package once it is installed, or the reason
//! Android gave for refusing it, with exit code 1. The installed app then appears in the Start
//! menu like any other. APKs up to 8 GiB can be installed, one at a time; a second install waits
//! for the first. It also installs an app that comes as a split-APK bundle (`.xapk`, `.apks`,
//! `.apkm`, told apart by what is in them): the base APK and the splits this computer's Android
//! needs (its ABI, x86_64 first; the density nearest the screen's; its languages and English;
//! every feature) go in one install, and the bundle's expansion files go to
//! `Android/obb/<package>/`. An Android App Bundle (`.aab`), an encrypted bundle and a bundle
//! whose splits are signed with other keys are refused before Android is started, with
//! `not installed (app-bundle):`, `(encrypted-bundle):`, `(split-signature-mismatch):` or
//! `(invalid-bundle):` and the reason. An app whose 64-bit code is for arm64-v8a only is
//! refused with `not installed (translation-off):` while the running Android does not
//! translate ARM code, before anything is sent. With `--json` it prints `installed`, `status` (`installed`, or the reason:
//! `incompatible`, `conflicting-signature`, `invalid-apk`, `insufficient-storage`, `downgrade`,
//! `blocked` or `other`), `package` and `message`. A refusal's line on standard error starts
//! with `not installed (<reason>):`. With `--progress` it first prints a line for each step,
//! for programs such as the install window: `stage starting` while Android starts,
//! `stage sending` and then `progress <percent>` as the APK goes to Android, and
//! `stage installing` once Android has all of it.
//!
//! `dsa apk-info` reads an APK on this computer and says what it is: its package, its name and
//! icon, its version, the Android versions it is made for, the permissions it asks for and the
//! certificate it is signed with. Of a split-APK bundle it says the same from the base APK, and
//! which of its files would be installed. When Android is running it also says what Android has of the
//! package, and whether installing the APK would be a new install, an update, the same version
//! again, a downgrade or an APK signed with another key; Android refuses the last two. It never
//! starts Android. With `--json` it prints `package`, `label`, `version_code`, `version_name`,
//! `min_sdk`, `min_android`, `target_sdk`, `target_android`, `size`, `permissions` (each with
//! `name`, `description` and `sensitive`), `icon` (`kind` `image` with `png` in base64, or
//! `adaptive` with a `background` and a `foreground` layer, each an `image`, a `color` as
//! `#AARRGGBB` or `unknown`), `signer` (`scheme` and `sha256`), `abis`, `android` (`running`,
//! `stopped` or `unreachable`), `installed` (`version_code`, `version_name` and `signers`, or
//! null) and `install` (`new`, `update`, `reinstall`, `downgrade`, `signature-mismatch`, or
//! null while Android is not running), and of what installing the file sends: `format` (`apk`,
//! `xapk`, `apks` or `apkm`), `apks` (the names of the APKs that would be installed, the base
//! first), `split_count` (how many of them are splits), `obbs` (the expansion files),
//! `total_size` (all of them, in bytes) and `install_abi` (the ABI chosen from the splits, or
//! null), and `runs_arm64`: whether this computer's Android runs `arm64-v8a` code, natively or
//! through its ARM translator (what the running Android's ABI list says, or while it is not
//! running, whether it starts with a translator), or null when the service cannot say. An app
//! whose native code is all for other processors may not run; one with `arm64-v8a` code runs
//! where `runs_arm64` is true, and one with only 32-bit ARM code does not, since no
//! translator runs it. A file it cannot read fails as `dsa install` does.
//!
//! `dsa open` sends a file from this computer to Android, which asks which app opens it; that
//! app shows in a window of its own. `dsa share` does the same for sharing the file with an
//! app. Android is started first when it is not running. Files up to 64 MiB can be sent.
//!
//! `dsa widgets list` (or `dsa widgets`) lists the widgets the apps in Android offer, each by
//! its provider (`package/class`), and the widgets placed on the desktop, each by its ID.
//! `dsa widgets add <provider>` places one; when its app asks the user to set it up first, its
//! setup shows in a window and the command waits for the user. With `--stack-with <id>` the new
//! widget joins the widget stack of that widget (which becomes one when it is in none), takes
//! the stack's size and is the one it shows; a widget that cannot take that size is not kept,
//! and the command says why. `dsa widgets settings <id>`
//! opens the setup of a placed widget again, for a widget whose app offers one, and waits for
//! the user in the same way. `dsa widgets remove <id>` removes one, with its window. Android
//! is started first when it is not running. With `--json`, `list` prints `providers` (each
//! with `provider`, `package`, `label`, `preview_png` in base64, its sizes in dp,
//! `resize_mode`, `needs_configuration`, `reconfigurable` and `app`, the name of the app that
//! offers it) and `widgets` (each with `id`, `provider`, `label`, `app` and its
//! `placement`, which has `stack`, with the stack's `id`, the widget's `order` in it and
//! whether it is `shown`, for a widget in a stack), `add` and `settings` print the widget, and
//! `remove` prints `removed` with the widget's ID.
//!
//! `dsa widgets list --by-app` lists the widgets grouped by the app that offers them, one
//! entry per app in name order, without the widgets' previews, so an app with hundreds of
//! widgets sends no hundreds of images. With `--json` it prints `apps` (each with `package`,
//! `app`, `icon_png` in base64 and `widgets`, each widget as above with an empty
//! `preview_png`) and `widgets`. `dsa widgets previews <provider>...` draws the previews of
//! up to 64 widgets, each the best its app gives: the layout it gives for a preview, drawn at
//! the widget's default size, else its preview image, else its icon. With `--json` it prints
//! `previews`, each with `provider`, `source` (`layout`, `image`, `icon` or `none`) and
//! `preview_png` in base64, in the order asked.
//!
//! `dsa widgets watch` prints the placed widgets, then a line each time one is placed or
//! removed, until it is stopped or Android stops. It does not start Android. With `--json` each
//! line is one JSON object: `{"event":"widgets","widgets":[...]}` first, then
//! `{"event":"placed","widget":{...}}` or `{"event":"removed","id":N}`.
//! With `--if-running`, `list`, `list --by-app` and `previews` do not start Android when it is
//! stopped; with `--json` they print `"running": false` and empty lists.
//!
//! `dsa apps list` (or `dsa apps`) lists the apps installed in Android that a launcher lists,
//! each with its package, name, version and size; `(system)` marks the apps that are part of
//! Android. `dsa apps info <package>` describes one: its version, its size (app, data and
//! cache), when it was installed and updated, and whether it can be uninstalled. Both have
//! Android read the sizes again first. `dsa apps uninstall <package>` uninstalls an app you
//! installed; an app that is part of Android stays, and the line on standard error starts with
//! `not uninstalled (<reason>):` (`not-installed`, `system-app`, `blocked` or `other`), with
//! exit code 1. Windows' list of installed apps runs it to uninstall an app from there.
//! `dsa apps settings <package>` opens Android's own settings of the app (its permissions,
//! storage and notifications) in a window, and `dsa apps settings` Android's list of every app.
//! Android is started first when it is not running, unless `list` is given `--if-running`,
//! which prints `"running": false` and an empty `apps` list under `--json` without starting it.
//! With `--json`, `list` prints `running` and `apps`, each
//! with `package`, `label`, `version_name`, `version_code`, `first_install_time_ms`,
//! `last_update_time_ms`, `system_app`, `app_bytes`, `data_bytes`, `cache_bytes`,
//! `total_bytes` and `icon_png` in base64; `info` prints one such object; `uninstall` prints
//! `package`, `uninstalled`, `status` and `message`; `settings` prints `opened` with the package,
//! or null for the list of apps.
//!
//! Each app of `list` and `info` also says how its native code runs: `primary_abi` (`x86_64`,
//! `arm64-v8a`, or empty for none), `native_abis` (the ABIs its APKs on the device hold
//! libraries for) and `run_as_arm`, the settings apps' "Run as ARM" switch: `on`, `available`,
//! and `reason`, why it cannot be changed (`system-app`, `no-arm-libraries`,
//! `translation-off` or `arm-only`; empty when it can). `dsa apps run-as-arm <package> on`
//! installs the app again from its APKs in Android with its ARM code, run through the
//! translator; `off` goes back to its x86_64 code. The app keeps its data. When Android cannot
//! change the ABI and keep the data, nothing changes and the line on standard error starts with
//! `not changed (data-would-be-erased):`, with exit code 1; `--erase-data` then does it and
//! erases the app's data. Other refusals have the same form with `not-installed`,
//! `system-app`, `no-libraries`, `translation-off` or `other`. With `--json` it prints
//! `package`, `status`, `on` and `message`.
//!
//! `dsa apps root <package> off|ask|remember` sets how far an app may elevate to root: `off`
//! (su does not exist for it), `ask` (each su call waits for the computer's administrator
//! approval) or `remember` (approved without asking, within a 15 minute grace). It needs
//! `dsa settings set root-elevation on` first, and moving an app to `remember` needs an
//! administrator. With `--json` it prints `package` and `level`. The running Android follows
//! the new level at once. Apps that share an Android user ID (`android:sharedUserId`) are one
//! group: the level is set for all of them, and one of them set to `off` keeps the whole group
//! from root. Each app of `list` and `info` says its `root` level (its group's) and its
//! `shared_user_id`, empty for an app with a user ID of its own.
//! Use `adb` in place of the package to set the adb shell level while developer mode is on.
//!
//! Each app of `list` and `info` also lists its launcher `shortcuts`, each with `id`, `label`,
//! `long_label`, `in_jump_list` (a static or dynamic shortcut, which the app's jump list shows)
//! and `pinned`, with `icon_png` in base64 under `--json`. `dsa apps shortcut <package> <id>`
//! starts one in a window of its own, starting Android first, as its jump list task does.
//! `dsa apps desktop-shortcut <package>` puts a shortcut to the app on the desktop, the
//! settings apps' "Create desktop shortcut": a `.lnk` on Windows, a launcher entry in the
//! desktop folder on Linux, an alias on macOS. It starts the app as its Start menu entry does
//! and goes when the app is uninstalled. With `--json` it prints `package`, `created` and
//! `path`.
//!
//! `dsa background list` (or `dsa background`) lists the apps that keep running in Android
//! with no window because they run a foreground service (music playback, a download, a VPN),
//! each with the notification the service keeps shown, and the active media sessions. It does
//! not start Android; one that is not running has none. `dsa background open <package>`
//! opens the app's window, and `dsa background stop <package>` stops the app (Android
//! force-stops it, which ends its services and frees its memory). With `--json`, `list`
//! prints `apps` (each with `package`, `label`, `title`, `text`, `actions` and `icon_png` in
//! base64) and `media` (each with `package`, `label`, `title`, `artist`, `album` and
//! `playback`: `playing`, `paused` or `stopped`), and `open` and `stop` print `opened` or
//! `stopped` with the package.
//!
//! `dsa freeze` stops every process of the Android until one of its windows is shown
//! again. Its notifications, alarms and widgets stop with it.
//!
//! `dsa logcat` prints Android's log as logcat's `threadtime` format does, with the year and in
//! UTC: the recent records the service holds, then each new one, until it is stopped (Ctrl+C).
//! Android sends its log only while something reads it, and nothing writes it to a file.
//! `-b` names the buffers, comma separated (`main`, `radio`, `events`, `system`, `crash`,
//! `stats`, `security`, `kernel`, or `all`; `main,system,crash` when not given). Each
//! `TAG:P` keeps the records of that tag at priority `P` and above (`V`, `D`, `I`, `W`, `E`,
//! `F`, or `S` for none), and `*:P` sets it for every other tag, as with logcat. `-d` prints
//! what Android's log holds now and ends. With `--json` each record is one JSON object on a
//! line (`time`, `time_ns`, `buffer`, `priority`, `pid`, `tid`, `uid`, `tag`, `message`, or
//! `dropped` for records that were lost because they came faster than they were read).
//!
//! `dsa logs collect -o <file.zip>` saves what a problem report needs as one zip archive:
//! Android's whole log, its tombstones, ANR traces and dropbox, pstore, a summary of the
//! system services' state, and the DSA logs of this computer that concern the user who runs
//! it, with what was kept when Android ended wrongly (`host/crash/`: dumps of the threads and
//! their stacks, and Android's last log lines). It takes a minute or more; `summary.txt` in the archive says what could not be gathered.
//!
//! The archive also holds one moment's memory: `host/memory.json` (what `dsa memory --json`
//! prints), taken as the request comes in, `host/memory.txt`, the latest memory lines of the
//! window manager, the graphics renderer and the service (`host/memory-lines.txt`), the guest
//! control daemon's kernel log lines (`host/channeld-kernel-log.txt`), Android's
//! `/proc/meminfo` (`android/proc-meminfo.txt`), `/proc/vmstat` twice ten seconds apart
//! (`android/proc-vmstat-0s.txt`, `android/proc-vmstat-10s.txt`), the kernel memory report
//! (`android/kernel-memory-report.txt`: slab, vmalloc by caller, threads, page tables, and what
//! the processes that read the most read and wrote), `dumpsys meminfo` and the SurfaceFlinger
//! buffers (`android/dumpsys.txt`), `dumpsys meminfo -a` of the system server, Google Play
//! services and the shown apps (`android/meminfo-detail.txt`), `dumpsys gfxinfo` of the shown
//! apps (`android/gfxinfo.txt`) and the system properties (`android/getprop.txt`).
//! `dsa memory snapshot -o <file.zip>` saves the same archive, for a memory report.
//!
//! `dsa settings` shows the settings the service keeps: the GPU the window manager renders on
//! (`render-gpu`: `display`, `integrated`, `discrete` or part of a GPU's name), whether
//! Android may be frozen when idle (`freeze`), whether text copied on the host can be pasted in
//! Android and the reverse (`clipboard`, on by default), whether web links apps in Android open
//! go to apps in Android instead of the default browser (`links-in-android`, off by default),
//! whether DSA (`program-updates`) and the Android image (`image-updates`) are updated,
//! whether DSA takes pre-releases as well as stable releases (`prerelease-updates`, the
//! pre-release channel, which starts from the installer that was used), and whether every DSA
//! process writes the input trace (`input-trace`) and each stage of each resize
//! (`resize-trace`) to its log, off by default. Those last five are the computer's, so only an
//! administrator changes them. Moving from the pre-release channel to the stable one never
//! installs a lower version: DSA waits until a stable release passes the one it has. On Linux
//! the channel chooses which of DSA's package repositories the system's package manager
//! reads. `developer-mode` (off by default) lets adb reach the
//! user's Android: while it is on, `adb connect 127.0.0.1:58526` connects, with no prompt to
//! accept in Android. `adb-port` picks another loopback port than 58526. `adb-auto-connect`
//! (on by default) attaches that port to this computer's adb server by itself while developer
//! mode is on, so `adb devices` and Android Studio list DSA without `adb connect`; `dsa
//! settings` says whether the adb server lists it. `stop-without-asking` (off by default)
//! is whether stopping an app that runs in the background skips the question that confirms it.
//! `touch-gestures-off` (on by default) turns
//! Windows 11's three- and four-finger touch gestures off while a DSA app window is in front,
//! so apps get every finger, and puts the user's own value back when another window comes to
//! the front; `dsa settings` says whether the window manager can do it on this computer.
//! `app-fullscreen` (`screen` by default) and `app-immersive` (`window` by default) say where
//! every app's full screen shows, `screen` or `window`: a clear request, and an app hiding both
//! its bars alone. An app's own choice (`dsa app-window --fullscreen`) wins over them.
//! `app-top-edge-reveal` (off by default) brings out a full screen window's title bar when the
//! pointer reaches the top edge of the screen; off, the pointer never does, as a game keeps it
//! there, and Alt pressed and released still shows the bar and Esc hides it. An app's own
//! choice (`dsa app-window --top-edge-reveal`) wins over it.
//! `cellular` (on by default) lets Android use the SIM in the computer for text messages, from its
//! next start; off, Android sees the SIM go at once. It does nothing without a SIM.
//! `start-at-sign-in` (on by default) starts the user's Android when they sign in, so the first
//! app opens without waiting for a boot; off, the window manager and the notification area icon
//! still start, and Android starts when an app opens, from Start or from `dsa start`.
//! `image-auto-restart` (on by default) restarts the user's running Android by itself into an
//! Android image the service downloaded: at once while no app window is open, and otherwise
//! after the desktop asks ([Restart now] or [Later], which waits until every window is closed);
//! off, the image is used the next time the user starts Android. `dsa android restart`
//! restarts Android into the waiting image now, whatever the setting, and `dsa android
//! version` says when one waits (`restart_pending` in its JSON; `dsa android restart --json`
//! prints `restarting`, the image or null, and `detail`). `dsa android restart --wait`
//! restarts a running Android even when no image waits, by stopping and starting it, and
//! returns once it runs again; the settings apps' Restart button runs it. `dsa status --json`
//! prints `start_button`, the status card's first button for the state: `start`, `restart`,
//! `starting`, `restarting` or `stopping`.
//! `dsa android install-image <folder>` installs the Android image in a folder on this
//! computer, such as a development build's: its signed `hosted-images.json` and the files it names.
//! It runs as administrator, and the image passes the same signature, rule and hash checks as
//! a downloaded one, then boots on trial the same way.
//! `host-certificates` (on by default) lets the user's Android trust, as system certificates,
//! the root certificates a user or an administrator added to this computer, such as those an
//! internet filter or a company proxy installs; the operating system's own are never given.
//! It applies at once. `dsa settings` lists the ones found and where (`imported_certificates`
//! in its JSON: `subject`, `issuer`, `source`, `location`, `sha256`, `not_after`).
//! `root-elevation` (off by default, the computer's, so an administrator changes it) lets apps
//! elevate to root through the computer's administrator approval, from the next start of
//! Android; `dsa apps root <package>` then sets each app's level.
//! `root-approval` (`admin` by default, each account's own) says how the account's root
//! requests are approved: `admin` asks the computer's administrator approval, and also checks
//! that the account's owner is present when another account gave it; `owner` asks only that
//! check. Switching to `owner` takes one administrator approval, which a caller that is not an
//! administrator is asked for in its own session; switching back to `admin` needs none. An
//! administrator names another account with `--account <id>` (its SID on Windows, `uid:<n>` on
//! Linux and macOS), to switch it back to `admin`. `dsa settings set root-elevation on
//! --root-approval owner --account <id>`, run as an administrator, turns the feature on and
//! sets the account's mode with the one approval.
//! `dsa settings set <name> <value>` changes one;
//! the switches take `on` or `off`. `dsa memory` shows how much memory the user's Android
//! takes of this computer: what its processes have alone and what they share, counted once, by
//! app, by service of Android's, by what its kernel uses it for and by program of DSA's, and then
//! what Android's own counters say. `dsa network` shows how the user's Android reaches
//! the network: this computer's own, NAT or none while it is not running, what
//! connects this computer, its addresses (a program on this computer reaches a server in
//! Android at any of them), who answers its DNS queries (this
//! computer's resolver, or the DNS servers it shows), its gateway and the
//! ports Android's apps listen on. With `--json` it prints `mode`, `connection` (`none`,
//! `ethernet`, `wifi`, `cellular`, or empty while nobody can say), `addresses`, `dns_servers`,
//! `gateway`, `problem`, `dns_resolver` (`host`, `network`, or empty while nobody can say) and
//! `listening_ports`. `dsa gpus` lists the
//! GPUs of this machine, for choosing the render GPU.
//!
//! `dsa arm-translation status` (or `dsa arm-translation`) says whether apps built only for
//! 64-bit ARM (`arm64-v8a`) can be installed and run: which translator Android uses (the
//! image's default one, a package the user installed, or Google's), whether the
//! `arm-translation` setting is on, and which ABIs the running Android installs apps for. An
//! x86_64 image carries a default translator, which Android uses from its first start; an arm64
//! image runs ARM apps itself and has none. `dsa arm-translation install <folder>` installs a
//! translation package, which is used in place of the default one: a folder holding
//! `arm-translation.json` and `system.img`, as `subsystems/dsa/guest/arm-translation/make-package.py`
//! makes one. Its image goes on the user's add-on disk, a disk the service builds and attaches
//! to the guest read only, so Android reads it once rather than through its encrypted data disk.
//! Android is started first when it is not running. `dsa arm-translation remove`
//! removes it, and the default translator, if the image has one, is used again;
//! `dsa arm-translation use-default` does the same, and refuses where there is no default
//! translator. Each applies from the next start of Android, and says so. With `--json` each
//! prints `package` (the installed one: `name`, `version`, `library`, `abis`, `license`, or
//! null), `default` (the image's default package, the same fields, or null), `translator`
//! (what Android uses from its next start: `source`, which is `default`, `user` or `google`,
//! with `name`, `version` and `license`, or null), `enabled`, `supported` (a translator is
//! used), `android` (`installed`, `active` and `abilist`, or null while Android is not running)
//! and `restart_needed`. `dsa settings set arm-translation off` keeps the package but boots
//! Android without any translator. The JSON also says `google_fetch_available`: whether
//! `fetch google` is offered here.
//!
//! `dsa arm-translation fetch google` gets Google's own ARM translator, which DSA does not ship:
//! it reads Google's list of emulator system images, downloads the Google APIs x86_64 image of
//! the Android version this computer's Android runs, checks it against the list's SHA-1 and
//! size, takes out only the translator's files, and installs them as a translation package. The
//! downloaded image is deleted afterwards. It first says where the download comes from and that
//! Google's Android SDK License (https://developer.android.com/studio/terms) covers it, and asks
//! before downloading; `--yes` agrees without asking, as the settings app does after its own
//! confirmation. A package from another translator, such as Digitalis, does the same job through
//! `dsa arm-translation install`. On an ARM64 computer Android runs ARM apps itself, so there is
//! nothing to fetch. The `DSA_GOOGLE_REPOSITORY` environment variable points at a mirror of
//! Google's repository (a URL or a folder) instead.
//!
//! `dsa stores status` (or `dsa stores`) says whether each alternative store DSA can install
//! (ONE store, Aurora Store, F-Droid, and microG, the open source stand-in for Google Play
//! services) is installed, which version, and what stands in its way. `dsa stores install
//! <store>` downloads the store's newest APKs from the project's official
//! address, checks that each is the store's package signed by the certificate DSA records for
//! it, and installs them as `dsa install` does. DSA ships none of them. A store is removed like any
//! other app, with `dsa apps uninstall`. microG is no store: it goes into the system as Google Play
//! does, from the next start of Android, and leaves it the same way with `dsa stores remove
//! microg`. It updates itself in the turns of the update checks, without a restart, unless Android's
//! own updates are turned off; installing it again brings a newer release at once, and makes a microG that
//! an older DSA installed as an app a part of the system, with its data. microG and Google Play
//! take the same package names, so microG is refused while Google Play is installed (and Google
//! Play while microG is), and the reason says what changing from one to the other deletes.
//!
//! `dsa gapps status` (or `dsa gapps`) says whether Google Play is installed: which LiteGapps
//! build, for which Android, where it came from, whether the running Android has it, and the
//! Android ID Google's page for uncertified devices asks for. DSA ships no Google app.
//! `dsa gapps install` has the service download the newest LiteGapps Core build for the Android
//! version and processor the running Android reports, check it, make a system image of its
//! apps and permission files, and put it on the user's add-on disk; with `--progress` it
//! prints a `stage` line as each step starts and as bytes arrive (`sending` is the image going
//! onto the disk); Android is started first when it is not running. `dsa gapps remove` removes
//! it without starting Android, so it also works while Google's apps keep Android from
//! starting: the image leaves the add-on disk, so the next start goes without them. An image
//! an older DSA kept on Android's own disk moves to the add-on disk at the first start after
//! the update, and leaves Android's disk then, or once Google Play is removed. Both apply from
//! Android's next start, and say so. An image an older DSA made is never laid over: the
//! service downloads the newest packages again at Android's next start and makes it again,
//! since no downloaded package is kept, and while it cannot, the status says to install Google
//! Play again. Google's apps follow Google's terms. With `--json` each prints `package` (`variant`,
//! `version`, `android_version`, `sdk`, `arch`, `file`, `source`, `md5`, `image_format`, or
//! null), `installed`, `reinstall_needed`, `android` (`installed`, `active`, `sdk`, `abi`,
//! `abilist` and `device_id`, or null while Android is not running), `restart_needed`,
//! `terms_url` and `registration_url`.
//!
//! `dsa drm widevine status` (or `dsa drm widevine`) says whether Widevine, the DRM module
//! streaming apps play protected video with, is installed: from which Google image, whether the
//! next start of Android has it, and whether the running Android was started with it. DSA ships
//! no Google software. `dsa drm widevine install` reads Google's list of emulator system images,
//! downloads the Google APIs image of the Android version and the processor this computer's
//! Android runs, checks it against the list's SHA-1 and size, takes Google's Widevine APEX out
//! of its vendor partition unchanged, and puts it on the user's add-on disk; the download is
//! deleted afterwards. An image or an APEX of another architecture or Android version is
//! refused, and so is an image without Widevine, and nothing is changed then. It first says
//! where the download comes from and that Google's Android SDK License covers it, and asks
//! before downloading; `--yes` agrees without asking, as the settings app does after its own
//! confirmation. `DSA_GOOGLE_REPOSITORY` points at a mirror of Google's repository, as for the
//! ARM translator. `dsa drm widevine remove` removes it, and with it the device certificates
//! Widevine kept. Neither needs Android running; both apply from Android's next start, and say
//! so. Widevine here is L3: streaming services send it standard definition at most, so for high
//! definition watch in this computer's own browser or app. With `--json` each prints `package`
//! (`apex`, `version`, `android_major`, `abi`, `source`, `size`, `sha256`, `license`, or null),
//! `installed`, `on_disk`, `running`, `active`, `restart_needed`, `security_level` and
//! `terms_url`.
//!
//! `dsa settings device` shows the device identity Android reports to its apps: what the user
//! chose, and each value as Android reports it from its next start.
//! `dsa settings set device.<field> <value>` changes one value: `manufacturer`, `brand`,
//! `model`, `device`, `name` (the product name), `characteristics` (the form factor, such as
//! `tablet`), `fingerprint` (the whole string), or one part of the fingerprint
//! (`fingerprint.release`, `fingerprint.id`, `fingerprint.incremental`, `fingerprint.type`,
//! `fingerprint.tags`), or `pc` (`true` or `false`: whether Android declares the device a PC,
//! which apps read to choose mouse and keyboard layouts; by default `true` on a desktop host
//! and `false` on a phone or tablet host). `dsa settings reset device` puts every value back to the image's own,
//! and `dsa settings reset device.<field>` one. Android reads them when it starts, so a change
//! applies from its next start. With `--json` it prints `chosen` and `effective`, each with the
//! fields above (`fingerprint_release` and so on for the parts).
//!
//! `dsa reset-data --yes` erases the user's Android data: the apps they installed, their
//! accounts and every app's data. It stops Android, puts a fresh data disk in place of theirs,
//! and the next start boots Android as it was first installed. The Android image and DSA's
//! settings stay. Without `--yes` it only says what would be lost. With `--json` it prints
//! `reset`.
//!
//! `dsa status` says `Active` only once Android has finished booting and its agent is connected.
//! An Android that runs but has taken too long is `Stalled`, and a line after the state says why
//! and what to do; so does `problem` in the JSON. Android keeps booting, so `dsa start --wait`
//! goes on waiting for it until `--timeout`, and then says the problem.
//!
//! `--json` prints what `status`, `start`, `stop`, `settings`, `memory` and `gpus` report as
//! one JSON object, for programs such as the settings app. Errors still go to standard error,
//! with exit code 1.
//!
//! `dsa update` installs the newest version of DSA now instead of when no Android is
//! running. It stops every user's Android, since the service restarts. With `--wait` it
//! waits for the service to come back and shows what it says about the update.
//!
//! The service is found at the platform's usual place: the named pipe `\\.\pipe\dsa-host`
//! on Windows, `/run/dsa/host.sock` on Linux, and
//! `~/Library/Application Support/DSA/host.sock` on macOS. `--pipe <name>` (Windows) and
//! `--socket <path>` (Linux, macOS) point elsewhere, as do the `DSA_PIPE` and `DSA_SOCKET`
//! environment variables.

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use dsa_host_core::alt_stores;
use dsa_host_core::android_api::SetGuestPort;
use dsa_host_core::android_api::{
    AndroidClient, AppRootStatus, ArmTranslationStatus, GappsStatus, SettingsReport,
};
use dsa_host_core::android_settings::{AndroidOptions, AndroidOptionsOf};
use dsa_host_core::apk::{InstallKind, InstallOutcome, InstalledPackage};
use dsa_host_core::apk_bundle::{Bundle, Device, InstallFile, Refusal, Selection};
use dsa_host_core::apk_info::{signing, ApkInfo, Icon, Layer, Vector};
use dsa_host_core::app_windows::{
    draws_in_title_bar, starts_below_title_bar, top_edge_reveal_from_name, top_edge_reveal_name,
    AppWindowSettings, DpiScaling, FullScreenDefaults, FullScreenPlace, BELOW_TITLE_BAR_BY_DEFAULT,
    SYSTEM_SCALED_BY_DEFAULT, TITLE_BAR_CONTRACT_BY_DEFAULT,
};
use dsa_host_core::arm_translation::{self, google};
use dsa_host_core::background::{BackgroundApp, BackgroundCommand, MediaSession, Playback};
use dsa_host_core::files::{FileAction, FileTransfer};
use dsa_host_core::gapps;
use dsa_host_core::graphics_state::GraphicsState;
use dsa_host_core::held_folders::FolderState;
use dsa_host_core::host_api::{
    ClientError, HostApiClient, HostConnectionKind, NetworkStatus, ProgramPhase, Status,
    StatusNews, StatusStream, TaskList,
};
use dsa_host_core::localhost_ports::Port;
use dsa_host_core::memory::MemorySnapshot;
use dsa_host_core::native_abi;
use dsa_host_core::session::{KeyMintKeyState, SessionState};
use dsa_host_core::tasks::{AppInfo, Task};
use dsa_host_core::touch_gestures::TouchGesturesState;
use dsa_host_core::update::versions::{Channel, VersionReport};
use dsa_host_core::widevine::{self, WidevineStatus};
use dsa_host_core::widgets::{
    group_by_app, Widget, WidgetApp, WidgetEvent, WidgetPreview, WidgetProvider,
};
use dsa_transport::{Connector, TransportError};
use serde_json::{json, Value};

pub const USAGE: &str =
    "usage: dsa <status [--no-start | --watch] | start | stop | freeze | update | \
     launch <package> [--wait-first-frame] | \
     tap <package> <x> <y> [--touch | --button primary|secondary|middle] [--hold <ms>] \
     [--window] | drag <package> <x,y;x,y;...>... [--ms <ms>] [--window] | \
     move <package> <x> <y> [--window] | scroll <package> <x> <y> <dx> <dy> [--window] | \
     text <package> <text> | tree <package> [<action> <node> [<value>]] | \
     screenshot <package> -o <file.png> [--window-size] | mcp --app <package>... | \
     stop-app <package> | \
     install <file.apk> [--progress] | apk-info <file.apk> | open <file> | share <file> | \
     tasks | settings [set <name> <value> | device | reset device[.<field>]] | \
     memory [--watch | snapshot -o <file.zip>] | \
     network | gpus | \
     widgets [list [--by-app] [--if-running] | previews <provider>... [--if-running] | \
     add <provider> | settings <id> | remove <id> | watch] | \
     apps [list [--if-running] | info <package> | uninstall <package> | settings [<package>] | \
     run-as-arm <package> on|off [--erase-data] | root <package> off|ask|remember | \
     shortcut <package> <id> | desktop-shortcut <package>] | \
     background [list | open <package> | stop <package>] | \
     app-window [<package> [--fixed-size on|off] [--start-size <w>x<h>|auto] \
     [--dpi-scaling app|system|system-forced|auto] [--below-title-bar on|off] \
     [--title-bar-contract on|off] [--keep-focus on|off] | <package> reset] | \
     games [list | keep-focus on|off <package>... | select-all | add <package>... | \
     remove <package>... | addable | watch] | \
     gamepads [list | watch | android <key> on|off | rumble <key>] | \
     keymap [list | show <package> | on|off <package> | delete <package> | \
     export <package> <file> | import <file> | look | design <design> | \
     design <package> <design>|default | hints on|off | effects on|off] | \
     key <package> <key>... [--hold <ms>] | \
     logcat [-d] [-b <buffers>] [<tag>[:<priority>] ...] | logs collect -o <file.zip> | \
     arm-translation [status | install <folder> | fetch google [--yes] | remove | use-default] | \
     files [open | winfsp | install-winfsp] | gapps [status | install [--progress] | remove] | \
     stores [status | install <store> [--progress] | remove microg] | \
     drm widevine [status | install [--yes] | remove] | \
     first-setup [status | downloads <choice>... | \
     apply <choice>... [--arm-folder <folder>] [--cancel-with-input] [--yes] | close] | \
     reset-data --yes | \
     backup [status | on | off [--delete-backups] | now | restore | key show | \
     key import <recovery key> | key export <file> | \
     key restore <file> <recovery key>] | \
     android [version | use <major>|latest [--erase-data] | restart | install-image <folder>] | \
     virtualization [plan <cause>... [--lang <tag>] | fix <cause>...|all] | \
     shell [--android <major>] [-- <command>...] | path [-u|-w] <path>> \
     [--wait] [--timeout <seconds>] [--json] [--pipe <name> | --socket <path>]";

pub mod app_screen;
pub mod desktop;
pub mod device;
pub mod first_setup;
pub mod game_controls;
pub mod logs;
pub mod mcp;
pub mod shell;

/// What to ask the service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Status,
    Start,
    Stop,
    /// Freeze the Android until one of its windows is shown again.
    Freeze,
    Update,
    /// Start an app in a window of its own; the package is in [`Invocation::package`].
    Launch,
    /// Press and release at [`Invocation::point`] in a task of [`Invocation::package`].
    Tap,
    /// Print an app's accessibility tree, or do an action on one of its nodes. What this and
    /// the next six are asked is in [`Invocation::app_screen`].
    Tree,
    /// Save a picture of an app's window.
    Screenshot,
    /// Move fingers along paths in an app.
    Drag,
    /// Move the mouse over an app.
    Move,
    /// Turn the wheel over an app.
    Scroll,
    /// Type text into an app.
    Text,
    /// Serve the commands of an app's window to a program that speaks MCP.
    Mcp,
    StopApp,
    /// Install an APK; the file is in [`Invocation::file`].
    Install,
    /// Say what an APK is, and what installing it would do; the file is in
    /// [`Invocation::file`].
    ApkInfo,
    /// Open a file in an app in Android; the file is in [`Invocation::file`].
    Open,
    /// Share a file with an app in Android; the file is in [`Invocation::file`].
    Share,
    /// List the app tasks Android shows as windows.
    Tasks,
    /// Show the settings, or change one ([`Invocation::change`]).
    Settings,
    /// Show how much memory the user's Android takes.
    Memory,
    /// Show how the user's Android reaches the network: the mode, its addresses and DNS.
    Network,
    /// List this machine's GPUs.
    Gpus,
    /// List, place or remove widgets ([`Invocation::widgets`]).
    Widgets,
    /// List, open or stop the apps that run in the background ([`Invocation::background`]).
    Background,
    /// Print Android's log ([`Invocation::log_filter`], [`Invocation::dump`]).
    Logcat,
    /// Save the diagnostics archive to [`Invocation::output`].
    LogsCollect,
    /// Save one moment's memory, with the diagnostics archive, to [`Invocation::output`].
    MemorySnapshot,
    /// Say whether ARM apps can run, and with which translation package.
    ArmTranslationStatus,
    /// Install the ARM translation package in the folder [`Invocation::file`].
    ArmTranslationInstall,
    /// Remove the ARM translation package.
    ArmTranslationRemove,
    /// Go back to the image's default ARM translator, removing the package installed in its
    /// place.
    ArmTranslationUseDefault,
    /// Make a translation package from Google's ARM translator, and install it.
    ArmTranslationFetchGoogle,
    /// Say whether Google Play is installed, and which build.
    GappsStatus,
    /// Download Google Play and install it.
    GappsInstall,
    /// Remove Google Play.
    GappsRemove,
    /// Say whether each alternative store is installed.
    StoresStatus,
    /// Download an alternative store, named in [`Invocation::package`], check it, and install
    /// it.
    StoresInstall,
    /// Go through the recommended first choices ([`Invocation::first_setup`]).
    FirstSetup,
    /// Take microG, named in [`Invocation::package`], out of the system.
    StoresRemove,
    /// Say whether Widevine is installed, and from which image.
    WidevineStatus,
    /// Take Widevine out of Google's emulator image and install it.
    WidevineInstall,
    /// Remove Widevine.
    WidevineRemove,
    /// List, describe or uninstall the installed apps, or open their settings in Android
    /// ([`Invocation::apps`]).
    Apps,
    /// Show or change the window settings of apps ([`Invocation::app_window`]).
    AppWindow,
    /// List the apps of the Games page, add or remove them, or turn keep focus on or off
    /// ([`Invocation::games`]).
    Games,
    /// List the controllers, give one to Android or take it away, or test its rumble
    /// ([`Invocation::gamepads`]).
    Gamepads,
    /// List, turn on or off, export or import the apps' key maps ([`Invocation::keymap`]).
    KeyMap,
    /// Press keys in an app's window as the keyboard would there ([`Invocation::key`]).
    Key,
    /// Say where the host's programs open Android's files.
    Files,
    /// Open Android's files in the host's file manager.
    FilesOpen,
    /// Say whether WinFsp, which shows Android's files on Windows, is installed, and where its
    /// package is.
    FilesWinFsp,
    /// Install WinFsp from its package beside DSA, as an administrator.
    FilesInstallWinFsp,
    /// Erase the user's Android data, once [`Invocation::yes`] confirms it.
    ResetData,
    /// Say where the user's app data backup stands.
    BackupStatus,
    /// Turn the user's backup on.
    BackupOn,
    /// Turn the user's backup off, deleting the backups when [`Invocation::delete_backups`].
    BackupOff,
    /// Back up every app now.
    BackupNow,
    /// Restore the apps and their data from the backup.
    BackupRestore,
    /// Print the backup's recovery key.
    BackupKeyShow,
    /// Keep the recovery key [`Invocation::backup_key`] as the backup key.
    BackupKeyImport,
    /// Write the KeyMint root key, encrypted under the backup key, to [`Invocation::key_file`].
    BackupKeyExport,
    /// Take the KeyMint root key from [`Invocation::key_file`] with the recovery key
    /// [`Invocation::backup_key`].
    BackupKeyRestore,
    /// Show the Android version that runs and the ones that can be chosen.
    AndroidVersion,
    /// Choose the Android version [`Invocation::android`] names.
    AndroidUse,
    /// Restart Android now into the downloaded image that waits for it.
    AndroidRestart,
    /// Install the Android image in the folder [`Invocation::file`] names.
    AndroidInstallImage,
    /// Say what [Fix and restart] changes for the causes in [`Invocation::virtualization`],
    /// and every text it shows, in [`Invocation::lang`]. Nothing is changed.
    VirtualizationPlan,
    /// Turn on the causes in [`Invocation::virtualization`] that read as off now, as an
    /// administrator. The exit code says how it went.
    VirtualizationFix,
}

/// What `dsa app-window` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppWindowAction {
    /// List every app's settings.
    List,
    /// Show one app's.
    Show(String),
    /// Change one app's: whether its windows keep their size, the size they open at
    /// (`Some(None)` for the size Android gives the task), and how it follows its window to a
    /// monitor of another scale, where it shows a clear full screen request and its bars
    /// hidden alone, whether it starts below the title bar, whether it draws in the title bar,
    /// whether it keeps its focus while another app's window has it, and whether the pointer
    /// at the top edge brings out its full screen title bar (`Some(None)` to follow the choice
    /// for every app).
    Set {
        package: String,
        fixed_size: Option<bool>,
        start_size: Option<Option<(u32, u32)>>,
        dpi_scaling: Option<DpiScaling>,
        fullscreen: Option<FullScreenPlace>,
        immersive: Option<FullScreenPlace>,
        below_title_bar: Option<bool>,
        title_bar_contract: Option<bool>,
        keep_focus: Option<bool>,
        top_edge_reveal: Option<Option<bool>>,
    },
    /// Put one app's back to the defaults.
    Reset(String),
}

/// What `dsa games` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GamesAction {
    /// List the installed games and the apps the user added, games first, with whether each
    /// keeps its focus.
    List,
    /// Turn keep focus on (`true`) or off for each app named.
    KeepFocus(bool, Vec<String>),
    /// Turn keep focus on for every app of the list, or off for every one when all are on.
    SelectAll,
    /// Add each app named to the list.
    Add(Vec<String>),
    /// Take each app named off the list; a game cannot be taken off.
    Remove(Vec<String>),
    /// List the installed apps that are not on the list, which Add app offers.
    Addable,
    /// Print the list, then print it again each time the installed apps change it.
    Watch,
}

impl GamesAction {
    /// The packages the action names, for the actions that take them.
    fn packages_mut(&mut self) -> Option<&mut Vec<String>> {
        match self {
            GamesAction::KeepFocus(_, packages)
            | GamesAction::Add(packages)
            | GamesAction::Remove(packages) => Some(packages),
            _ => None,
        }
    }
}

/// A start size as `dsa app-window --start-size` takes it: `auto`, or `<width>x<height>` in
/// density-independent pixels.
pub fn parse_start_size(value: &str) -> Result<Option<(u32, u32)>, String> {
    let lower = value.trim().to_ascii_lowercase();
    if lower == "auto" {
        return Ok(None);
    }
    let size = lower.split_once('x').and_then(|(width, height)| {
        Some((width.trim().parse().ok()?, height.trim().parse().ok()?))
    });
    match size {
        Some(size) => Ok(Some(size)),
        None => Err(format!(
            "--start-size is auto or a size such as 400x700, not {value:?}"
        )),
    }
}

/// How an app follows its window to a monitor of another scale, as `dsa app-window
/// --dpi-scaling` takes it: `app`, `system`, `system-forced` or `auto`.
pub fn parse_dpi_scaling(value: &str) -> Result<DpiScaling, String> {
    DpiScaling::from_name(&value.trim().to_ascii_lowercase()).ok_or_else(|| {
        format!("--dpi-scaling is app, system, system-forced or auto, not {value:?}")
    })
}

/// Where an app's full screen shows, as `dsa app-window --fullscreen` and `--immersive`
/// take it (`flag`): `screen`, `window` or `default`.
pub fn parse_full_screen_place(flag: &str, value: &str) -> Result<FullScreenPlace, String> {
    FullScreenPlace::from_name(&value.trim().to_ascii_lowercase())
        .ok_or_else(|| format!("{flag} is screen, window or default, not {value:?}"))
}

/// Whether an app's full screen title bar comes out at the top edge, as `dsa app-window
/// --top-edge-reveal` takes it: `on`, `off`, or `default` to follow the `app-top-edge-reveal`
/// setting for every app (`None`).
pub fn parse_top_edge_reveal(value: &str) -> Result<Option<bool>, String> {
    let lower = value.trim().to_ascii_lowercase();
    let lower = match lower.as_str() {
        "true" | "yes" | "1" => "on",
        "false" | "no" | "0" => "off",
        other => other,
    };
    top_edge_reveal_from_name(lower)
        .ok_or_else(|| format!("--top-edge-reveal is on, off or default, not {value:?}"))
}

/// What `dsa apps` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppsAction {
    /// List every app.
    List,
    /// Describe one app.
    Info(String),
    /// Uninstall one app.
    Uninstall(String),
    /// Open Android's settings of one app, or Android's list of every app.
    Settings(Option<String>),
    /// Install one app again with its ARM code (`true`) or its x86_64 code.
    RunAsArm(String, bool),
    /// Set how far one app may elevate to root: the package and "off", "ask" or "remember".
    Root(String, String),
    /// Start one of an app's shortcuts: the package and the shortcut's ID.
    Shortcut(String, String),
    /// Put a shortcut of one app on the desktop.
    DesktopShortcut(String),
}

/// What `dsa widgets` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WidgetAction {
    /// List the widgets on offer and the ones placed.
    List,
    /// List the widgets on offer grouped by app, without their previews, and the ones placed.
    ListByApp,
    /// Draw the previews of these widgets.
    Previews(Vec<String>),
    /// Place a widget of this provider, in the stack of the widget with this ID when it is
    /// above 0.
    Add(String, i32),
    /// Remove the widget with this ID.
    Remove(i32),
    /// Open the settings of the widget with this ID again.
    Settings(i32),
    /// Print the placed widgets, then each change, until stopped.
    Watch,
}

/// What `dsa background` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackgroundAction {
    /// List the apps that run in the background and the media sessions.
    List,
    /// Open this package's window.
    Open(String),
    /// Stop this package.
    Stop(String),
}

/// A setting `dsa settings set` changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    RenderGpu(String),
    /// Which Vulkan implementation the renderer uses: auto, native or dozen.
    VulkanDriver(String),
    Freeze(bool),
    /// A port of an app, opened or closed at this computer's localhost.
    LocalhostPort(SetGuestPort),
    LinksInAndroid(bool),
    Clipboard(bool),
    ProgramUpdates(bool),
    /// Whether pre-releases are taken too: the release channel.
    PrereleaseUpdates(bool),
    ImageUpdates(bool),
    InputTrace(bool),
    ResizeTrace(bool),
    /// The most memory Android may use, in MiB; 0 for no limit.
    MemoryLimit(u32),
    DeveloperMode(bool),
    AdbPort(u16),
    AdbAutoConnect(bool),
    ArmTranslation(bool),
    /// Show the device identity.
    ShowDevice,
    /// Change one value of the device identity.
    Device(dsa_host_core::device_identity::Field, String),
    /// Put one value of the device identity, or all of them, back to the image's own.
    ResetDevice(Option<dsa_host_core::device_identity::Field>),
    StopWithoutAsking(bool),
    FileSharing(bool),
    /// The folders to share, in the order the service keeps them.
    SharedFolders(Vec<String>),
    TouchGesturesOff(bool),
    /// Where every app's clear full screen request shows.
    AppFullScreen(FullScreenPlace),
    /// Where every app that hides both its bars alone shows.
    AppImmersive(FullScreenPlace),
    /// Whether every app's full screen title bar comes out at the top edge.
    AppTopEdgeReveal(bool),
    ImageAutoRestart(bool),
    StartAtSignIn(bool),
    /// Whether Android uses the SIM in this computer for text messages.
    Cellular(bool),
    HostCertificates(bool),
    RootElevation(bool),
    /// How the account's root requests are approved: "admin" or "owner".
    RootApproval(String),
    /// The computer's install mode.
    InstallPolicy(dsa_host_core::install_policy::Mode),
    /// The whole install allowlist.
    InstallAllowlist(Vec<dsa_host_core::install_policy::AllowEntry>),
    /// One entry more on the install allowlist.
    InstallAllowlistAdd(dsa_host_core::install_policy::AllowEntry),
    /// One entry off the install allowlist.
    InstallAllowlistRemove(dsa_host_core::install_policy::AllowEntry),
}

impl Change {
    /// The name of the setting the change is to, as the organization's policy names what it
    /// manages; `None` for a setting no policy decides.
    fn managed_name(&self) -> Option<&'static str> {
        use dsa_host_core::android_policy::settings_names as names;
        Some(match self {
            Change::RootElevation(_) => names::ROOT_ELEVATION,
            Change::RootApproval(_) => names::ROOT_APPROVAL,
            Change::DeveloperMode(_) => names::DEVELOPER_MODE,
            Change::InstallPolicy(_) => names::INSTALL_POLICY,
            Change::InstallAllowlist(_)
            | Change::InstallAllowlistAdd(_)
            | Change::InstallAllowlistRemove(_) => names::INSTALL_ALLOWLIST,
            _ => return None,
        })
    }
}

impl Change {
    fn parse(name: &str, value: &str) -> Result<Change, String> {
        let switch = || match value.to_ascii_lowercase().as_str() {
            "on" | "true" | "yes" | "1" => Ok(true),
            "off" | "false" | "no" | "0" => Ok(false),
            _ => Err(format!("{name} is on or off, not {value:?}")),
        };
        if let Some(field) = name.strip_prefix("device.") {
            return device::parse_set(field, value);
        }
        match name {
            "render-gpu" => Ok(Change::RenderGpu(value.to_string())),
            "vulkan-driver" => dsa_host_core::settings::normalise_vulkan_driver(
                value,
                dsa_host_core::IDENTITY.short,
            )
            .map(Change::VulkanDriver),
            "freeze" => switch().map(Change::Freeze),
            "clipboard" => switch().map(Change::Clipboard),
            "links-in-android" => switch().map(Change::LinksInAndroid),
            "program-updates" => switch().map(Change::ProgramUpdates),
            "prerelease-updates" => switch().map(Change::PrereleaseUpdates),
            "image-updates" => switch().map(Change::ImageUpdates),
            "input-trace" => switch().map(Change::InputTrace),
            "resize-trace" => switch().map(Change::ResizeTrace),
            "root-elevation" => switch().map(Change::RootElevation),
            "install-policy" => {
                dsa_host_core::install_policy::Mode::parse(value).map(Change::InstallPolicy)
            }
            "install-allowlist" => parse_install_allowlist(value).map(Change::InstallAllowlist),
            "install-allowlist-add" => {
                dsa_host_core::install_policy::AllowEntry::parse(value)
                    .map(Change::InstallAllowlistAdd)
            }
            "install-allowlist-remove" => {
                dsa_host_core::install_policy::AllowEntry::parse(value)
                    .map(Change::InstallAllowlistRemove)
            }
            "root-approval" => dsa_host_core::root_approval::ApprovalMode::from_code(value)
                .map(|mode| Change::RootApproval(mode.code().to_string()))
                .ok_or_else(|| format!("root-approval is admin or owner, not {value:?}")),
            "memory-limit" => parse_memory_limit(value).map(Change::MemoryLimit),
            "developer-mode" => switch().map(Change::DeveloperMode),
            "adb-auto-connect" => switch().map(Change::AdbAutoConnect),
            "arm-translation" => switch().map(Change::ArmTranslation),
            "cellular" => switch().map(Change::Cellular),
            "stop-without-asking" => switch().map(Change::StopWithoutAsking),
            "file-sharing" => switch().map(Change::FileSharing),
            "shared-folders" => parse_shared_folders(value).map(Change::SharedFolders),
            // Scripts written before may still set it.
            "advanced-networking" => Err(
                "there is no advanced-networking to choose any more: Android's apps are on this \
                 computer's own network, as its programs are"
                    .into(),
            ),
            "touch-gestures-off" => switch().map(Change::TouchGesturesOff),
            "app-fullscreen" => parse_full_screen_place(name, value).map(Change::AppFullScreen),
            "app-immersive" => parse_full_screen_place(name, value).map(Change::AppImmersive),
            "app-top-edge-reveal" => switch().map(Change::AppTopEdgeReveal),
            "image-auto-restart" => switch().map(Change::ImageAutoRestart),
            "start-at-sign-in" => switch().map(Change::StartAtSignIn),
            "host-certificates" => switch().map(Change::HostCertificates),
            "adb-port" => match value.parse::<u16>() {
                Ok(port) if port > 0 => Ok(Change::AdbPort(port)),
                _ => Err(format!(
                    "adb-port is a TCP port from 1 to 65535, not {value:?}"
                )),
            },
            // How the settings app opens and closes a port; its page is where a user does.
            "localhost-port" => parse_localhost_port(value).map(Change::LocalhostPort),
            _ => Err(format!(
                "there is no setting {name:?}; the settings are render-gpu, freeze, \
                 clipboard, links-in-android, program-updates, prerelease-updates, \
                 image-updates, input-trace, resize-trace, root-elevation, root-approval, \
                 install-policy, install-allowlist, install-allowlist-add, \
                 install-allowlist-remove, memory-limit, developer-mode, adb-port, adb-auto-connect, \
                 arm-translation, cellular, stop-without-asking, file-sharing, shared-folders, \
                 touch-gestures-off, app-fullscreen, app-immersive, \
                 app-top-edge-reveal, image-auto-restart, start-at-sign-in, host-certificates, \
                 vulkan-driver and \
                 device.<field>"
            )),
        }
    }
}

/// What the settings app gives `dsa settings set localhost-port`: the app's package, the port it
/// listens on, with `/udp` for one of UDP, on or off, and the host's port where that is another,
/// such as `com.example.notes:8080=on:9090` or `com.example.notes:5353/udp=on`.
fn parse_localhost_port(value: &str) -> Result<SetGuestPort, String> {
    let wrong = || {
        format!("localhost-port is <package>:<port>[/udp]=on or off, and then :<port> for another port of this computer, not {value:?}")
    };
    let number = |text: &str| {
        (text.parse::<u16>().ok())
            .filter(|port| *port > 0)
            .map(u32::from)
            .ok_or_else(|| format!("a port is a number from 1 to 65535, not {text:?}"))
    };
    let (whose, wanted) = value.split_once('=').ok_or_else(wrong)?;
    let (owner, port) = whose.rsplit_once(':').ok_or_else(wrong)?;
    let port: Port = port.parse()?;
    let (open, host_port) = match wanted.split_once(':') {
        Some((open, host_port)) => (open, number(host_port)?),
        None => (wanted, 0),
    };
    Ok(SetGuestPort {
        owner: owner.into(),
        port: port.number.into(),
        udp: port.udp,
        open: match open {
            "on" => true,
            "off" => false,
            _ => return Err(wrong()),
        },
        host_port,
    })
}

/// The allowlist `dsa settings set install-allowlist` takes: `none`, or entries separated by
/// `;`, each a signing certificate's SHA-256 and optionally a space and a package, such as
/// `ab12...ef com.example.notes; cd34...01`.
fn parse_install_allowlist(
    value: &str,
) -> Result<Vec<dsa_host_core::install_policy::AllowEntry>, String> {
    if value.trim().eq_ignore_ascii_case("none") {
        return Ok(Vec::new());
    }
    let items: Vec<&str> = value.split(';').collect();
    dsa_host_core::install_policy::parse_allowlist(&items).map_err(|why| {
        format!(
            "install-allowlist is none or entries separated by ';', each a certificate's SHA-256 \
             and optionally a package: {why}"
        )
    })
}

/// The folders `dsa settings set shared-folders` takes: `all`, `none`, or names separated by
/// commas, such as `Documents,Pictures`.
fn parse_shared_folders(value: &str) -> Result<Vec<String>, String> {
    let names: Vec<String> = match value.trim().to_ascii_lowercase().as_str() {
        "all" => return Ok(dsa_host_core::file_share::all_folders()),
        "none" | "" => return Ok(Vec::new()),
        _ => value
            .split(',')
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty())
            .collect(),
    };
    dsa_host_core::file_share::normalise_folders(&names).map_err(|why| {
        format!("shared-folders is all, none or a list such as Documents,Pictures: {why}")
    })
}

/// A memory limit as `dsa settings set memory-limit` takes it: `auto` (no fixed
/// limit), or a size in MiB, with `G` or `GB` for GiB.
fn parse_memory_limit(value: &str) -> Result<u32, String> {
    let lower = value.trim().to_ascii_lowercase();
    if lower == "auto" || lower == "0" {
        return Ok(0);
    }
    let (number, scale) = match lower.strip_suffix("gb").or_else(|| lower.strip_suffix('g')) {
        Some(gib) => (gib, 1024),
        None => (lower.strip_suffix("mb").unwrap_or(&lower), 1),
    };
    number
        .trim()
        .parse::<u32>()
        .ok()
        .and_then(|n| n.checked_mul(scale))
        .filter(|mb| *mb >= 2048)
        .ok_or_else(|| {
            format!(
                "memory-limit is auto or a size of at least 2048 MiB (such as 8192 or 8G), \
                 not {value:?}"
            )
        })
}

/// What can start a host service or ensure it is running.
pub trait ServiceStarter: Send + Sync {
    /// Starts the service if it is not already running, waiting until it enters the
    /// running state or its local transport is available.
    fn start_service(&self) -> Result<(), String>;
}

#[cfg(windows)]
impl ServiceStarter for dsa_host_windows::scm::WindowsServiceStarter {
    fn start_service(&self) -> Result<(), String> {
        self.start()
    }
}

/// The default service starter for this platform, when using the standard endpoint.
pub fn default_starter(endpoint: Option<&str>) -> Option<Box<dyn ServiceStarter>> {
    if endpoint.is_some() {
        return None;
    }
    #[cfg(windows)]
    {
        Some(Box::new(dsa_host_windows::scm::WindowsServiceStarter::new(
            "DsaHost",
            "DSA",
            Duration::from_secs(30),
        )))
    }
    #[cfg(target_os = "macos")]
    {
        Some(Box::new(LaunchAgentStarter {
            wait: Duration::from_secs(30),
        }))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        None
    }
}

/// Starts the user's launchd agent on macOS when its socket is not there, and waits for the
/// socket.
#[cfg(target_os = "macos")]
pub struct LaunchAgentStarter {
    pub wait: Duration,
}

#[cfg(target_os = "macos")]
impl ServiceStarter for LaunchAgentStarter {
    fn start_service(&self) -> Result<(), String> {
        let socket = default_socket()?;
        if dsa_transport::socket_path::connect(&socket).is_ok() {
            return Ok(());
        }
        let uid = dsa_host_unix::socket::current_uid();
        // Armed before the start, so a socket made at once is not missed.
        let mut starts = dsa_host_unix::socket_starts::SocketStarts::new(socket.clone());
        dsa_host_core::follower::ServiceStarts::arm(&mut starts);
        dsa_host_macos::launchd::launchctl(&dsa_host_macos::launchd::start_command(uid)).map_err(
            |why| {
                format!(
                    "{why}; install the agent with `dsa-hostd install-agent` if it is not \
                     installed"
                )
            },
        )?;
        // Tried at once, then each time the socket is made in its folder; the time limit
        // bounds that wait.
        let deadline = Instant::now() + self.wait;
        let reached = dsa_host_core::follower::reach_until(&mut starts, deadline, || {
            dsa_transport::socket_path::connect(&socket).ok()
        });
        if reached.is_some() {
            return Ok(());
        }
        Err(format!(
            "the DSA agent did not open {} within {} seconds",
            socket.display(),
            self.wait.as_secs()
        ))
    }
}

/// How long the service may take to answer `dsa update`: it may download the setup file
/// first.
const UPDATE_ANSWER_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// How long `dsa start --wait` waits unless told otherwise: longer than Android may take to
/// finish booting before it is reported as stalled, so that report is what ends the wait.
const START_TIMEOUT: Duration = Duration::from_secs(360);

/// How long the other waits last unless told otherwise.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);

/// A parsed command line.
#[derive(Debug, Clone, PartialEq)]
pub struct Invocation {
    pub command: Command,
    /// Wait until the Android has started or stopped, instead of returning at once.
    pub wait: bool,
    pub timeout: Duration,
    /// Where the service is, when not at the usual place.
    pub endpoint: Option<String>,
    /// The app to launch, for `dsa launch`.
    pub package: Option<String>,
    /// The file to install, open or share, for `dsa install`, `dsa open` and `dsa share`.
    pub file: Option<std::path::PathBuf>,
    /// The setting to change, for `dsa settings set`.
    pub change: Option<Change>,
    /// What to do with widgets, for `dsa widgets`.
    pub widgets: Option<WidgetAction>,
    /// What to do with the installed apps, for `dsa apps`.
    pub apps: Option<AppsAction>,
    /// What to do with the apps that run in the background, for `dsa background`.
    pub background: Option<BackgroundAction>,
    /// What to do with the window settings of apps, for `dsa app-window`.
    pub app_window: Option<AppWindowAction>,
    /// What to do with the Games page's apps, for `dsa games`.
    pub games: Option<GamesAction>,
    /// What to do with the controllers, for `dsa gamepads`.
    pub gamepads: Option<game_controls::GamepadsAction>,
    /// What to do with the key maps, for `dsa keymap`.
    pub keymap: Option<game_controls::KeyMapAction>,
    /// The keys `dsa key` presses, and in which app.
    pub key: Option<game_controls::KeyPress>,
    /// Print the answer as JSON.
    pub json: bool,
    /// Print each step of `dsa install` as it happens.
    pub progress: bool,
    /// Which records `dsa logcat` prints.
    pub log_filter: Option<dsa_host_core::guest_log::LogFilter>,
    /// `dsa logcat -d`: print what Android's log holds now and end.
    pub dump: bool,
    /// Where `dsa logs collect` saves the archive.
    pub output: Option<std::path::PathBuf>,
    /// `dsa launch --wait-first-frame`: wait for the new window's first frame and say when it
    /// came.
    pub wait_first_frame: bool,
    /// Where `dsa tap` presses, in Android display pixels from the task's top left corner.
    pub point: Option<(u32, u32)>,
    /// `dsa reset-data --yes`: the user confirmed that their Android data goes. `dsa
    /// arm-translation fetch google --yes`: the user agreed to download from Google.
    pub yes: bool,
    /// `dsa android use <major>`: the version to follow.
    pub android: Option<Channel>,
    /// `dsa android use <major> --erase-data`: the user agreed that moving to an older Android
    /// erases its data.
    pub erase_data: bool,
    /// `dsa status --no-start`: ask a running service only, and never start one. A settings
    /// app follows an update this way while setup has stopped the service, so it does not
    /// start the old service again under setup.
    pub no_start: bool,
    /// `dsa apps list --if-running` and `dsa widgets list|previews --if-running`: ask Android
    /// only when it is already running, and print an empty answer without starting it when it
    /// is stopped.
    pub if_running: bool,
    /// `dsa status --watch`: print the status as it is, then again at each change, one JSON
    /// line each, and say when settings or the Android versions changed, until the process is
    /// ended. A settings app follows the service this way instead of asking every few
    /// seconds. Never starts the service.
    pub watch: bool,
    /// `dsa backup key import <key>`: the recovery key to keep.
    pub backup_key: Option<String>,
    /// `dsa backup key export|restore <file>`: the key backup file.
    pub key_file: Option<String>,
    /// `dsa backup off --delete-backups`: remove the backups made so far and their key.
    pub delete_backups: bool,
    /// `dsa virtualization plan|fix <cause>...`: the causes of virtualization being off, by
    /// their names in `dsa status --json`.
    pub virtualization: Vec<String>,
    /// `dsa virtualization plan --lang <tag>`: the language of the texts.
    pub lang: Option<String>,
    /// `dsa virtualization fix --from-setup`: setup runs it, as the system, after the user
    /// agreed (or an unattended installation set `DSA_ENABLE_VIRTUALIZATION`).
    pub from_setup: bool,
    /// `dsa settings set ... --account <id>`: the account whose root approval mode is set.
    pub account: Option<String>,
    /// `dsa settings set root-elevation on --root-approval <mode>`: the root approval mode to
    /// set with turning the feature on.
    pub root_approval: Option<String>,
    /// How `dsa tap` presses.
    pub tap: app_screen::TapOptions,
    /// What to do in an app's window, for `dsa tree`, `screenshot`, `drag`, `move`, `scroll`,
    /// `text` and `mcp`.
    pub app_screen: Option<app_screen::AppScreen>,
    /// What to do with the first setup, for `dsa first-setup`.
    pub first_setup: Option<first_setup::FirstSetupAction>,
}

impl Command {
    /// Whether [`app_screen::parse`] reads the command's words.
    fn is_app_screen(self) -> bool {
        matches!(
            self,
            Command::Tree
                | Command::Screenshot
                | Command::Drag
                | Command::Move
                | Command::Scroll
                | Command::Text
                | Command::Mcp
        )
    }
}

/// Whether `name` can be an Android package name: dot-separated parts of letters, digits
/// and underscores.
fn is_package_name(name: &str) -> bool {
    !name.is_empty()
        && name.split('.').all(|part| {
            !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
}

/// Whether `command` takes `--yes`: the commands that ask before they act.
fn takes_yes(command: Option<Command>) -> bool {
    matches!(
        command,
        Some(
            Command::ResetData
                | Command::ArmTranslationFetchGoogle
                | Command::WidevineInstall
                | Command::FirstSetup
        )
    )
}

/// Parses the arguments after the program name.
pub fn parse(args: &[String]) -> Result<Invocation, String> {
    let mut command: Option<Command> = None;
    let mut wait = false;
    let mut timeout = None;
    let mut endpoint = None;
    let mut package = None;
    let mut file = None;
    let mut change = None;
    let mut widgets = None;
    let mut apps = None;
    let mut background = None;
    let mut app_window: Option<AppWindowAction> = None;
    let mut games: Option<GamesAction> = None;
    let mut game_words: Vec<String> = Vec::new();
    let mut hold: Option<String> = None;
    let mut json = false;
    let mut yes = false;
    let mut android = None;
    let mut erase_data = false;
    let mut no_start = false;
    let mut if_running = false;
    let mut watch = false;
    let mut first_setup = None;
    let mut backup_key = None;
    let mut key_file = None;
    let mut delete_backups = false;
    let mut progress = false;
    let mut buffers: u32 = 0;
    let mut tags = Vec::new();
    let mut dump = false;
    let mut output = None;
    let mut wait_first_frame = false;
    let mut coordinates: Vec<u32> = Vec::new();
    let mut virtualization = Vec::new();
    let mut lang = None;
    let mut from_setup = false;
    let mut account = None;
    let mut root_approval = None;
    let mut tap = app_screen::TapOptions::default();
    let mut screen_words: Vec<String> = Vec::new();
    let mut args = args.iter().peekable();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "tree" if command.is_none() => command = Some(Command::Tree),
            "screenshot" if command.is_none() => command = Some(Command::Screenshot),
            "drag" if command.is_none() => command = Some(Command::Drag),
            "move" if command.is_none() => command = Some(Command::Move),
            "scroll" if command.is_none() => command = Some(Command::Scroll),
            "text" if command.is_none() => command = Some(Command::Text),
            "mcp" if command.is_none() => command = Some(Command::Mcp),
            // The commands of an app's window read their own words, all but the options every
            // command takes. After `--` even those are words.
            word if command.is_some_and(Command::is_app_screen)
                && !matches!(word, "--json" | "--timeout" | "--pipe" | "--socket") =>
            {
                screen_words.push(word.to_string());
                if word == "--" {
                    screen_words.extend(args.by_ref().cloned());
                }
            }
            "logcat" if command.is_none() => command = Some(Command::Logcat),
            "app-window" if command.is_none() => command = Some(Command::AppWindow),
            "games" if command.is_none() => command = Some(Command::Games),
            "gamepads" if command.is_none() => command = Some(Command::Gamepads),
            "keymap" if command.is_none() => command = Some(Command::KeyMap),
            "key" if command.is_none() => command = Some(Command::Key),
            word if matches!(
                command,
                Some(Command::Gamepads) | Some(Command::KeyMap) | Some(Command::Key)
            ) && !word.starts_with("--") =>
            {
                game_words.push(word.to_string());
            }
            "--hold" if command == Some(Command::Key) => {
                let value = args
                    .next()
                    .ok_or("--hold needs the milliseconds to hold the keys, such as --hold 500")?;
                hold = Some(value.clone());
            }
            "list" if command == Some(Command::Games) && games.is_none() => {
                games = Some(GamesAction::List);
            }
            "select-all" if command == Some(Command::Games) && games.is_none() => {
                games = Some(GamesAction::SelectAll);
            }
            "add" if command == Some(Command::Games) && games.is_none() => {
                games = Some(GamesAction::Add(Vec::new()));
            }
            "remove" if command == Some(Command::Games) && games.is_none() => {
                games = Some(GamesAction::Remove(Vec::new()));
            }
            "addable" if command == Some(Command::Games) && games.is_none() => {
                games = Some(GamesAction::Addable);
            }
            "watch" if command == Some(Command::Games) && games.is_none() => {
                games = Some(GamesAction::Watch);
            }
            "keep-focus" if command == Some(Command::Games) && games.is_none() => {
                let value = args
                    .next()
                    .ok_or("dsa games keep-focus needs on or off, then the apps' packages")?;
                let on = match value.to_ascii_lowercase().as_str() {
                    "on" | "true" | "yes" | "1" => true,
                    "off" | "false" | "no" | "0" => false,
                    _ => return Err(format!("dsa games keep-focus is on or off, not {value:?}")),
                };
                games = Some(GamesAction::KeepFocus(on, Vec::new()));
            }
            name if command == Some(Command::Games)
                && games
                    .as_mut()
                    .is_some_and(|games| games.packages_mut().is_some())
                && !name.starts_with('-') =>
            {
                if !is_package_name(name) {
                    return Err(format!(
                        "{name:?} is not a package name; dsa games lists them, such as \
                         com.example.chess"
                    ));
                }
                if let Some(packages) = games.as_mut().and_then(GamesAction::packages_mut) {
                    packages.push(name.to_string());
                }
            }
            name if command == Some(Command::AppWindow)
                && app_window.is_none()
                && !name.starts_with('-') =>
            {
                if !is_package_name(name) {
                    return Err(format!(
                        "{name:?} is not a package name; dsa apps list shows them, such as \
                         com.example.notes"
                    ));
                }
                app_window = Some(AppWindowAction::Show(name.to_string()));
            }
            "reset" if command == Some(Command::AppWindow) => match app_window.take() {
                Some(AppWindowAction::Show(package)) => {
                    app_window = Some(AppWindowAction::Reset(package));
                }
                _ => return Err("dsa app-window reset follows the app's package".into()),
            },
            flag @ ("--fixed-size"
            | "--start-size"
            | "--dpi-scaling"
            | "--fullscreen"
            | "--immersive"
            | "--below-title-bar"
            | "--title-bar-contract"
            | "--keep-focus"
            | "--top-edge-reveal")
                if command == Some(Command::AppWindow) =>
            {
                let value = args.next().ok_or_else(|| format!("{flag} needs a value"))?;
                let (
                    package,
                    mut fixed_size,
                    mut start_size,
                    mut dpi_scaling,
                    mut fullscreen,
                    mut immersive,
                    mut below_title_bar,
                    mut title_bar_contract,
                    mut keep_focus,
                    mut top_edge_reveal,
                ) = match app_window.take() {
                    Some(AppWindowAction::Show(package)) => (
                        package, None, None, None, None, None, None, None, None, None,
                    ),
                    Some(AppWindowAction::Set {
                        package,
                        fixed_size,
                        start_size,
                        dpi_scaling,
                        fullscreen,
                        immersive,
                        below_title_bar,
                        title_bar_contract,
                        keep_focus,
                        top_edge_reveal,
                    }) => (
                        package,
                        fixed_size,
                        start_size,
                        dpi_scaling,
                        fullscreen,
                        immersive,
                        below_title_bar,
                        title_bar_contract,
                        keep_focus,
                        top_edge_reveal,
                    ),
                    _ => return Err(format!("dsa app-window {flag} follows the app's package")),
                };
                let on_or_off = |value: &str| match value.to_ascii_lowercase().as_str() {
                    "on" | "true" | "yes" | "1" => Ok(true),
                    "off" | "false" | "no" | "0" => Ok(false),
                    _ => Err(format!("{flag} is on or off, not {value:?}")),
                };
                match flag {
                    "--fixed-size" => fixed_size = Some(on_or_off(value)?),
                    "--below-title-bar" => below_title_bar = Some(on_or_off(value)?),
                    "--title-bar-contract" => title_bar_contract = Some(on_or_off(value)?),
                    "--keep-focus" => keep_focus = Some(on_or_off(value)?),
                    "--top-edge-reveal" => {
                        top_edge_reveal = Some(parse_top_edge_reveal(value)?);
                    }
                    "--start-size" => start_size = Some(parse_start_size(value)?),
                    "--dpi-scaling" => dpi_scaling = Some(parse_dpi_scaling(value)?),
                    "--fullscreen" => fullscreen = Some(parse_full_screen_place(flag, value)?),
                    _ => immersive = Some(parse_full_screen_place(flag, value)?),
                }
                app_window = Some(AppWindowAction::Set {
                    package,
                    fixed_size,
                    start_size,
                    dpi_scaling,
                    fullscreen,
                    immersive,
                    below_title_bar,
                    title_bar_contract,
                    keep_focus,
                    top_edge_reveal,
                });
            }
            "apps" if command.is_none() => command = Some(Command::Apps),
            "files" if command.is_none() => command = Some(Command::Files),
            "open" if command == Some(Command::Files) => command = Some(Command::FilesOpen),
            "winfsp" if command == Some(Command::Files) => command = Some(Command::FilesWinFsp),
            "install-winfsp" if command == Some(Command::Files) => {
                command = Some(Command::FilesInstallWinFsp)
            }
            "list" if command == Some(Command::Apps) && apps.is_none() => {
                apps = Some(AppsAction::List);
            }
            action @ ("info" | "uninstall") if command == Some(Command::Apps) && apps.is_none() => {
                let package = args.next().ok_or_else(|| {
                    format!(
                        "dsa apps {action} needs the app's package, such as com.example.notes; \
                         dsa apps list shows them"
                    )
                })?;
                if !is_package_name(package) {
                    return Err(format!(
                        "{package:?} is not a package name; dsa apps list shows them, such as \
                         com.example.notes"
                    ));
                }
                apps = Some(if action == "info" {
                    AppsAction::Info(package.clone())
                } else {
                    AppsAction::Uninstall(package.clone())
                });
            }
            "settings" if command == Some(Command::Apps) && apps.is_none() => {
                apps = Some(AppsAction::Settings(None));
            }
            "desktop-shortcut" if command == Some(Command::Apps) && apps.is_none() => {
                let package = args.next().ok_or_else(|| {
                    "dsa apps desktop-shortcut needs the app's package, such as \
                     com.example.notes; dsa apps list shows them"
                        .to_string()
                })?;
                if !is_package_name(package) {
                    return Err(format!(
                        "{package:?} is not a package name; dsa apps list shows them, such as \
                         com.example.notes"
                    ));
                }
                apps = Some(AppsAction::DesktopShortcut(package.clone()));
            }
            "shortcut" if command == Some(Command::Apps) && apps.is_none() => {
                let usage = "dsa apps shortcut needs the app's package and the shortcut's ID, \
                             such as dsa apps shortcut com.example.chat new-chat; dsa apps info \
                             <package> --json lists them";
                let package = args.next().ok_or_else(|| usage.to_string())?;
                if !is_package_name(package) {
                    return Err(format!(
                        "{package:?} is not a package name; dsa apps list shows them, such as \
                         com.example.notes"
                    ));
                }
                let id = args.next().ok_or_else(|| usage.to_string())?;
                if !dsa_host_core::tasks::is_valid_shortcut_id(id) {
                    return Err(format!("{id:?} is not a shortcut ID; {usage}"));
                }
                apps = Some(AppsAction::Shortcut(package.clone(), id.clone()));
            }
            "run-as-arm" if command == Some(Command::Apps) && apps.is_none() => {
                let usage = "dsa apps run-as-arm needs the app's package and on or off, such as \
                             dsa apps run-as-arm com.example.game on";
                let package = args.next().ok_or_else(|| usage.to_string())?;
                if !is_package_name(package) {
                    return Err(format!(
                        "{package:?} is not a package name; dsa apps list shows them, such as \
                         com.example.notes"
                    ));
                }
                let on = match args
                    .next()
                    .map(|value| value.to_ascii_lowercase())
                    .as_deref()
                {
                    Some("on") => true,
                    Some("off") => false,
                    _ => return Err(usage.to_string()),
                };
                apps = Some(AppsAction::RunAsArm(package.clone(), on));
            }
            "root" if command == Some(Command::Apps) && apps.is_none() => {
                let usage = "dsa apps root needs the app's package and off, ask or remember, \
                             such as dsa apps root com.example.backup ask";
                let package = args.next().ok_or_else(|| usage.to_string())?;
                let package = dsa_host_core::root_elevation::package_for_name(package);
                if !is_package_name(package) {
                    return Err(format!(
                        "{package:?} is not a package name; dsa apps list shows them, such as \
                         com.example.notes"
                    ));
                }
                let level = match args
                    .next()
                    .map(|value| value.to_ascii_lowercase())
                    .as_deref()
                {
                    Some("off") => "off",
                    Some("ask") => "ask",
                    Some("remember") => "remember",
                    _ => return Err(usage.to_string()),
                };
                apps = Some(AppsAction::Root(package.to_string(), level.to_string()));
            }
            name if command == Some(Command::Apps)
                && apps == Some(AppsAction::Settings(None))
                && !name.starts_with('-') =>
            {
                if !is_package_name(name) {
                    return Err(format!(
                        "{name:?} is not a package name; dsa apps list shows them, such as \
                         com.example.notes"
                    ));
                }
                apps = Some(AppsAction::Settings(Some(name.to_string())));
            }
            "logs" if command.is_none() => match args.next().map(String::as_str) {
                Some("collect") => command = Some(Command::LogsCollect),
                _ => return Err(format!("dsa logs takes collect -o <file.zip>\n{USAGE}")),
            },
            "arm-translation" if command.is_none() => {
                // A bare option such as --json belongs to the default action, status.
                let action = match args.peek() {
                    Some(next) if next.starts_with("--") => None,
                    _ => args.next().map(String::as_str),
                };
                command = Some(match action {
                    None | Some("status") => Command::ArmTranslationStatus,
                    Some("install") => {
                        let folder = args.next().ok_or(
                            "dsa arm-translation install needs the folder of the translation \
                             package",
                        )?;
                        file = Some(std::path::PathBuf::from(folder));
                        Command::ArmTranslationInstall
                    }
                    Some("remove") => Command::ArmTranslationRemove,
                    Some("use-default") => Command::ArmTranslationUseDefault,
                    Some("fetch") => match args.next().map(String::as_str) {
                        Some("google") => Command::ArmTranslationFetchGoogle,
                        _ => {
                            return Err(format!(
                                "dsa arm-translation fetch takes google, the translator Google's \
                                 emulator images carry\n{USAGE}"
                            ))
                        }
                    },
                    Some(other) => {
                        return Err(format!(
                            "dsa arm-translation takes status, install <folder>, fetch google, \
                             remove or use-default, not {other:?}\n{USAGE}"
                        ))
                    }
                });
            }
            "drm" if command.is_none() => {
                match args.next().map(String::as_str) {
                    Some("widevine") => {}
                    other => {
                        return Err(format!(
                            "dsa drm takes widevine, the one DRM module DSA installs, not \
                             {other:?}\n{USAGE}"
                        ))
                    }
                }
                // A bare option such as --json belongs to the default action, status.
                let action = match args.peek() {
                    Some(next) if next.starts_with("--") => None,
                    _ => args.next().map(String::as_str),
                };
                command = Some(match action {
                    None | Some("status") => Command::WidevineStatus,
                    Some("install") => Command::WidevineInstall,
                    Some("remove") => Command::WidevineRemove,
                    Some(other) => {
                        return Err(format!(
                            "dsa drm widevine takes status, install or remove, not \
                             {other:?}\n{USAGE}"
                        ))
                    }
                });
            }
            "gapps" if command.is_none() => {
                // A bare option such as --json belongs to the default action, status.
                let action = match args.peek() {
                    Some(next) if next.starts_with("--") => None,
                    _ => args.next().map(String::as_str),
                };
                command = Some(match action {
                    None | Some("status") => Command::GappsStatus,
                    Some("install") => Command::GappsInstall,
                    Some("remove") => Command::GappsRemove,
                    Some(other) => {
                        return Err(format!(
                            "dsa gapps takes status, install or remove, not {other:?}\n{USAGE}"
                        ))
                    }
                });
            }
            "first-setup" if command.is_none() => {
                // The words of its own, up to the options every command takes.
                let mut words = Vec::new();
                while let Some(word) = args.next_if(|word| {
                    !word.starts_with("--")
                        || matches!(word.as_str(), "--arm-folder" | "--cancel-with-input")
                }) {
                    words.push(word.clone());
                    if word == "--arm-folder" {
                        words.extend(args.next().cloned());
                    }
                }
                first_setup = Some(first_setup::parse(&words)?);
                command = Some(Command::FirstSetup);
            }
            "stores" if command.is_none() => {
                // A bare option such as --json belongs to the default action, status.
                let action = match args.peek() {
                    Some(next) if next.starts_with("--") => None,
                    _ => args.next().map(String::as_str),
                };
                command = Some(match action {
                    None | Some("status") => Command::StoresStatus,
                    Some("install") => {
                        let name = args.next().ok_or_else(|| {
                            format!(
                                "dsa stores install needs the store: {}\n{USAGE}",
                                alt_stores::StoreId::codes(", ")
                            )
                        })?;
                        let id = alt_stores::StoreId::parse(name)?;
                        package = Some(id.code().to_string());
                        Command::StoresInstall
                    }
                    Some("remove") => {
                        let name = args.next().map_or("", String::as_str);
                        let id = alt_stores::StoreId::parse(name);
                        if id != Ok(alt_stores::StoreId::MicroG) {
                            return Err(format!(
                                "dsa stores remove takes microg alone; a store is removed like \
                                 any other app: dsa apps uninstall <package>\n{USAGE}"
                            ));
                        }
                        package = Some(alt_stores::StoreId::MicroG.code().to_string());
                        Command::StoresRemove
                    }
                    Some(other) => {
                        return Err(format!(
                            "dsa stores takes status, install or remove, not {other:?}\n{USAGE}"
                        ))
                    }
                });
            }
            "backup" if command.is_none() => {
                let action = match args.peek() {
                    Some(next) if next.starts_with("--") => None,
                    _ => args.next().map(String::as_str),
                };
                command = Some(match action {
                    None | Some("status") => Command::BackupStatus,
                    Some("on") => Command::BackupOn,
                    Some("off") => Command::BackupOff,
                    Some("now") => Command::BackupNow,
                    Some("restore") => Command::BackupRestore,
                    Some("key") => match args.next().map(String::as_str) {
                        Some("show") => Command::BackupKeyShow,
                        Some(verb @ ("export" | "restore")) => {
                            let Some(file) = args.next().filter(|f| !f.starts_with("--")) else {
                                return Err(format!(
                                    "dsa backup key {verb} takes the key backup file\n{USAGE}"
                                ));
                            };
                            key_file = Some(file.clone());
                            if verb == "export" {
                                Command::BackupKeyExport
                            } else {
                                let mut words = Vec::new();
                                while let Some(word) = args.peek() {
                                    if word.starts_with("--") {
                                        break;
                                    }
                                    words.push(args.next().unwrap().clone());
                                }
                                if words.is_empty() {
                                    return Err(format!(
                                        "dsa backup key restore takes the recovery key\n{USAGE}"
                                    ));
                                }
                                backup_key = Some(words.join(" "));
                                Command::BackupKeyRestore
                            }
                        }
                        Some("import") => {
                            // A recovery key may be written with spaces, as several words.
                            let mut words = Vec::new();
                            while let Some(word) = args.peek() {
                                if word.starts_with("--") {
                                    break;
                                }
                                words.push(args.next().unwrap().clone());
                            }
                            if words.is_empty() {
                                return Err(format!(
                                    "dsa backup key import takes the recovery key\n{USAGE}"
                                ));
                            }
                            backup_key = Some(words.join(" "));
                            Command::BackupKeyImport
                        }
                        other => {
                            return Err(format!(
                                "dsa backup key takes show, import, export or restore, not {other:?}\n{USAGE}"
                            ))
                        }
                    },
                    Some(other) => {
                        return Err(format!(
                            "dsa backup takes status, on, off, now, restore or key, not \
                             {other:?}\n{USAGE}"
                        ))
                    }
                });
            }
            "-d" if command == Some(Command::Logcat) => dump = true,
            "-b" if command == Some(Command::Logcat) => {
                let names = args
                    .next()
                    .ok_or("-b needs the log buffers, such as main,system,crash")?;
                buffers |= dsa_host_core::guest_log::LogFilter::parse_buffers(names)?;
            }
            "snapshot" if command == Some(Command::Memory) => {
                command = Some(Command::MemorySnapshot)
            }
            "-o" | "--output"
                if matches!(
                    command,
                    Some(Command::LogsCollect | Command::MemorySnapshot)
                ) =>
            {
                let path = args
                    .next()
                    .ok_or("-o needs the file to save the archive to")?;
                output = Some(std::path::PathBuf::from(path));
            }
            spec if command == Some(Command::Logcat) && !spec.starts_with('-') => {
                tags.push(dsa_host_core::guest_log::LogFilter::parse_spec(spec)?);
            }
            "status" | "start" | "stop" | "freeze" | "update" | "launch" | "tap" | "stop-app"
            | "install" | "apk-info" | "open" | "share" | "tasks" | "settings" | "memory"
            | "gpus" | "widgets" | "background" | "network"
                if command.is_none() =>
            {
                command = Some(match arg.as_str() {
                    "status" => Command::Status,
                    "start" => Command::Start,
                    "freeze" => Command::Freeze,
                    "update" => Command::Update,
                    "launch" => Command::Launch,
                    "tap" => Command::Tap,
                    "stop-app" => Command::StopApp,
                    "install" => Command::Install,
                    "apk-info" => Command::ApkInfo,
                    "open" => Command::Open,
                    "share" => Command::Share,
                    "tasks" => Command::Tasks,
                    "settings" => Command::Settings,
                    "memory" => Command::Memory,
                    "network" => Command::Network,
                    "gpus" => Command::Gpus,
                    "widgets" => Command::Widgets,
                    "background" => Command::Background,
                    _ => Command::Stop,
                });
            }
            "set" if command == Some(Command::Settings) && change.is_none() => {
                let name = args
                    .next()
                    .ok_or("dsa settings set needs a setting and a value")?;
                let value = args
                    .next()
                    .ok_or_else(|| format!("dsa settings set {name} needs a value"))?;
                change = Some(Change::parse(name, value)?);
            }
            "reset" if command == Some(Command::Settings) && change.is_none() => {
                let name = args
                    .next()
                    .ok_or("dsa settings reset needs device or device.<field>")?;
                change = Some(device::parse_reset(name)?);
            }
            "device" if command == Some(Command::Settings) && change.is_none() => {
                change = Some(Change::ShowDevice);
            }
            "list" if command == Some(Command::Widgets) && widgets.is_none() => {
                widgets = Some(WidgetAction::List);
            }
            "--by-app" if command == Some(Command::Widgets) => match widgets {
                None | Some(WidgetAction::List) | Some(WidgetAction::ListByApp) => {
                    widgets = Some(WidgetAction::ListByApp);
                }
                _ => return Err("--by-app goes with dsa widgets list".into()),
            },
            "previews" if command == Some(Command::Widgets) && widgets.is_none() => {
                let mut providers = Vec::new();
                while let Some(provider) = args.next_if(|arg| !arg.starts_with('-')) {
                    if !dsa_host_core::widgets::valid_provider_name(provider) {
                        return Err(format!(
                            "{provider:?} is not a widget's provider; dsa widgets list shows \
                             them, such as com.example.clock/.ClockWidget"
                        ));
                    }
                    providers.push(provider.clone());
                }
                if providers.is_empty() {
                    return Err(
                        "dsa widgets previews needs the widgets' providers; dsa widgets list \
                         shows them"
                            .into(),
                    );
                }
                if providers.len() > dsa_host_core::widgets::MAX_PREVIEWS_ASKED {
                    return Err(format!(
                        "dsa widgets previews draws at most {} previews at once",
                        dsa_host_core::widgets::MAX_PREVIEWS_ASKED
                    ));
                }
                widgets = Some(WidgetAction::Previews(providers));
            }
            "watch" if command == Some(Command::Widgets) && widgets.is_none() => {
                widgets = Some(WidgetAction::Watch);
            }
            "add" if command == Some(Command::Widgets) && widgets.is_none() => {
                let provider = args.next().ok_or(
                    "dsa widgets add needs the widget's provider; dsa widgets list shows them",
                )?;
                if !dsa_host_core::widgets::valid_provider_name(provider) {
                    return Err(format!(
                        "{provider:?} is not a widget's provider; dsa widgets list shows them, \
                         such as com.example.clock/.ClockWidget"
                    ));
                }
                let stack_with = if args.next_if(|arg| *arg == "--stack-with").is_some() {
                    let id = args.next().ok_or(
                        "--stack-with needs the ID of a placed widget; dsa widgets list shows them",
                    )?;
                    id.parse()
                        .ok()
                        .filter(|id: &i32| *id > 0)
                        .ok_or_else(|| format!("a widget's ID is a number above 0, not {id:?}"))?
                } else {
                    0
                };
                widgets = Some(WidgetAction::Add(provider.clone(), stack_with));
            }
            verb @ ("remove" | "settings")
                if command == Some(Command::Widgets) && widgets.is_none() =>
            {
                let id = args.next().ok_or_else(|| {
                    format!("dsa widgets {verb} needs the widget's ID; dsa widgets list shows them")
                })?;
                let id: i32 = id
                    .parse()
                    .ok()
                    .filter(|id: &i32| *id > 0)
                    .ok_or_else(|| format!("a widget's ID is a number above 0, not {id:?}"))?;
                widgets = Some(if verb == "remove" {
                    WidgetAction::Remove(id)
                } else {
                    WidgetAction::Settings(id)
                });
            }
            "list" if command == Some(Command::Background) && background.is_none() => {
                background = Some(BackgroundAction::List);
            }
            verb @ ("open" | "stop")
                if command == Some(Command::Background) && background.is_none() =>
            {
                let name = args.next().ok_or_else(|| {
                    format!(
                        "dsa background {verb} needs the app's package; dsa background lists \
                         them"
                    )
                })?;
                if !dsa_host_core::background::valid_package(name) || !is_package_name(name) {
                    return Err(format!(
                        "{name:?} is not a package name; name the app by its package, such as \
                         com.example.music"
                    ));
                }
                background = Some(if verb == "open" {
                    BackgroundAction::Open(name.clone())
                } else {
                    BackgroundAction::Stop(name.clone())
                });
            }
            "--json" => json = true,
            "--yes" if takes_yes(command) => yes = true,
            "android" if command.is_none() => {
                let action = match args.peek() {
                    Some(next) if next.starts_with("--") => None,
                    _ => args.next().map(String::as_str),
                };
                command = Some(match action {
                    None | Some("version") => Command::AndroidVersion,
                    Some("use") => {
                        let chosen = args.next().ok_or(
                            "dsa android use needs the Android major version, such as 17, or \
                             latest; dsa android version lists the supported ones",
                        )?;
                        android = Some(Channel::parse(chosen).ok_or_else(|| {
                            format!(
                                "{chosen:?} is not an Android major version; give a number such \
                                 as 17, or latest"
                            )
                        })?);
                        Command::AndroidUse
                    }
                    Some("restart") => Command::AndroidRestart,
                    Some("install-image") => {
                        let folder = args.next().filter(|f| !f.starts_with("--")).ok_or(
                            "dsa android install-image needs the folder that holds the image: \
                             its signed hosted-images.json and the files it names",
                        )?;
                        file = Some(std::path::PathBuf::from(folder));
                        Command::AndroidInstallImage
                    }
                    Some(other) => {
                        return Err(format!(
                            "dsa android takes version, use <major>, restart or install-image \
                             <folder>, not {other:?}\n{USAGE}"
                        ))
                    }
                });
            }
            "--erase-data"
                if command == Some(Command::AndroidUse)
                    || matches!(apps, Some(AppsAction::RunAsArm(..))) =>
            {
                erase_data = true
            }
            "--no-start" if command == Some(Command::Status) => no_start = true,
            "--if-running" if matches!(command, Some(Command::Apps | Command::Widgets)) => {
                if_running = true;
            }
            "--watch" if matches!(command, Some(Command::Status | Command::Memory)) => watch = true,
            "--delete-backups" if command == Some(Command::BackupOff) => delete_backups = true,
            "reset-data" if command.is_none() => command = Some(Command::ResetData),
            "--progress"
                if matches!(
                    command,
                    Some(Command::Install | Command::GappsInstall | Command::StoresInstall)
                ) =>
            {
                progress = true
            }
            "--wait-first-frame" if command == Some(Command::Launch) => wait_first_frame = true,
            "--touch" if command == Some(Command::Tap) => tap.touch = true,
            "--window" if command == Some(Command::Tap) => {
                tap.space = dsx_window::gestures::Space::Window;
            }
            "--button" if command == Some(Command::Tap) => {
                let name = args.next().map(String::as_str).unwrap_or_default();
                tap.button = Some(app_screen::mouse_button(name)?);
            }
            "--hold" if command == Some(Command::Tap) => {
                let value = args.next().map(String::as_str);
                tap.hold_ms = Some(app_screen::milliseconds("--hold", value)?);
            }
            number
                if command == Some(Command::Tap)
                    && package.is_some()
                    && coordinates.len() < 2
                    && !number.starts_with('-') =>
            {
                let value: u32 = number
                    .parse()
                    .map_err(|_| format!("a point is two whole numbers, not {number:?}"))?;
                coordinates.push(value);
            }
            name if matches!(
                command,
                Some(Command::Launch | Command::Tap | Command::StopApp)
            ) && package.is_none()
                && !name.starts_with('-') =>
            {
                if !is_package_name(name) {
                    return Err(format!(
                        "{name:?} is not a package name; name the app by its package, such as \
                         com.android.settings"
                    ));
                }
                package = Some(name.to_string());
            }
            name if matches!(command, Some(Command::Install | Command::ApkInfo))
                && file.is_none()
                && !name.starts_with("--") =>
            {
                file = Some(std::path::PathBuf::from(name));
            }
            name if matches!(command, Some(Command::Open | Command::Share))
                && file.is_none()
                && !name.starts_with('-') =>
            {
                file = Some(std::path::PathBuf::from(name));
            }
            "virtualization" if command.is_none() => {
                command = Some(match args.next().map(String::as_str) {
                    Some("plan") => Command::VirtualizationPlan,
                    Some("fix") => Command::VirtualizationFix,
                    other => {
                        return Err(format!(
                            "dsa virtualization takes plan or fix, not {other:?}\n{USAGE}"
                        ))
                    }
                });
            }
            "--lang" if command == Some(Command::VirtualizationPlan) => {
                let tag = args
                    .next()
                    .ok_or("--lang needs a language tag, such as ko or pt-BR")?;
                lang = Some(tag.clone());
            }
            "--from-setup" if command == Some(Command::VirtualizationFix) => from_setup = true,
            "--account" if command == Some(Command::Settings) => {
                let id = args
                    .next()
                    .filter(|id| !id.starts_with("--"))
                    .ok_or("--account needs the account's ID: its SID on Windows, uid:<n> on Linux and macOS")?;
                account = Some(id.to_string());
            }
            "--root-approval" if command == Some(Command::Settings) => {
                let mode = args.next().map(String::as_str).unwrap_or_default();
                let mode = dsa_host_core::root_approval::ApprovalMode::from_code(mode)
                    .ok_or_else(|| format!("--root-approval is admin or owner, not {mode:?}"))?;
                root_approval = Some(mode.code().to_string());
            }
            word if matches!(
                command,
                Some(Command::VirtualizationPlan | Command::VirtualizationFix)
            ) && !word.starts_with("--") =>
            {
                virtualization.push(word.to_string());
            }
            "--wait" => wait = true,
            "--timeout" => {
                let value = args.next().ok_or("--timeout needs a number of seconds")?;
                let seconds: u64 = value
                    .parse()
                    .map_err(|_| format!("--timeout needs a number of seconds, not {value:?}"))?;
                timeout = Some(Duration::from_secs(seconds));
            }
            "--pipe" | "--socket" => {
                let value = args.next().ok_or_else(|| format!("{arg} needs a value"))?;
                endpoint = Some(value.clone());
            }
            other => return Err(format!("unexpected {other:?}\n{USAGE}")),
        }
    }
    let command = command.ok_or(USAGE)?;
    let app_screen = command
        .is_app_screen()
        .then(|| app_screen::parse(command, &screen_words))
        .transpose()?;
    let widgets = (command == Command::Widgets).then(|| widgets.unwrap_or(WidgetAction::List));
    let apps = (command == Command::Apps).then(|| apps.unwrap_or(AppsAction::List));
    if if_running {
        match command {
            Command::Apps if matches!(apps, Some(AppsAction::List)) => {}
            Command::Apps => return Err("--if-running goes with dsa apps list".into()),
            Command::Widgets
                if matches!(
                    widgets,
                    Some(WidgetAction::List | WidgetAction::ListByApp | WidgetAction::Previews(_))
                ) => {}
            Command::Widgets => {
                return Err(
                    "--if-running goes with dsa widgets list or dsa widgets previews".into(),
                );
            }
            _ => {
                return Err(
                    "--if-running goes with dsa apps list or dsa widgets list or previews".into(),
                );
            }
        }
    }
    let app_window =
        (command == Command::AppWindow).then(|| app_window.unwrap_or(AppWindowAction::List));
    match &games {
        Some(GamesAction::KeepFocus(_, packages)) if packages.is_empty() => {
            return Err(
                "dsa games keep-focus on|off needs the apps' packages; dsa games lists \
                        them"
                    .into(),
            );
        }
        Some(GamesAction::Add(packages)) if packages.is_empty() => {
            return Err(
                "dsa games add needs the apps' packages; dsa games addable lists them".into(),
            );
        }
        Some(GamesAction::Remove(packages)) if packages.is_empty() => {
            return Err("dsa games remove needs the apps' packages; dsa games lists them".into());
        }
        _ => {}
    }
    let games = (command == Command::Games).then(|| games.unwrap_or(GamesAction::List));
    let gamepads = match command {
        Command::Gamepads => Some(game_controls::parse_gamepads(&game_words)?),
        _ => None,
    };
    let keymap = match command {
        Command::KeyMap => Some(game_controls::parse_keymap(&game_words)?),
        _ => None,
    };
    let key = match command {
        Command::Key => Some(game_controls::parse_key(&game_words, hold.as_deref())?),
        _ => None,
    };
    let background =
        (command == Command::Background).then(|| background.unwrap_or(BackgroundAction::List));
    if command == Command::Install && file.is_none() {
        return Err(format!(
            "dsa install needs the APK file to install\n{USAGE}"
        ));
    }
    if command == Command::ApkInfo && file.is_none() {
        return Err(format!("dsa apk-info needs the APK file to read\n{USAGE}"));
    }
    if matches!(command, Command::Open | Command::Share) && file.is_none() {
        return Err(format!(
            "dsa {} needs the file to send to Android\n{USAGE}",
            if command == Command::Open {
                "open"
            } else {
                "share"
            }
        ));
    }
    if command == Command::MemorySnapshot && output.is_none() {
        return Err(format!(
            "dsa memory snapshot needs the file to save it to, such as -o memory.zip\n{USAGE}"
        ));
    }
    if command == Command::LogsCollect && output.is_none() {
        return Err(format!(
            "dsa logs collect needs the file to save the archive to, such as -o diag.zip\n{USAGE}"
        ));
    }
    let filter = dsa_host_core::guest_log::LogFilter {
        buffers: if buffers == 0 {
            dsa_host_core::guest_log::DEFAULT_BUFFERS
        } else {
            buffers
        },
        tags,
    };
    let log_filter = (command == Command::Logcat).then_some(filter);
    if command == Command::StopApp && package.is_none() {
        return Err(format!(
            "dsa stop-app needs the package of the app to stop, such as com.example.music\n\
             {USAGE}"
        ));
    }
    if command == Command::Launch && package.is_none() {
        return Err(format!(
            "dsa launch needs the package of the app to start, such as com.android.settings\n\
             {USAGE}"
        ));
    }
    if command == Command::Tap && (package.is_none() || coordinates.len() != 2) {
        return Err(format!(
            "dsa tap needs the app's package and the point to press, such as \
             dsa tap com.android.settings 200 300\n{USAGE}"
        ));
    }
    let point = match coordinates[..] {
        [x, y] if command == Command::Tap => Some((x, y)),
        _ => None,
    };
    if command == Command::VirtualizationFix {
        let words: Vec<&str> = virtualization.iter().map(String::as_str).collect();
        dsa_host_core::virtualization_fix::parse_requested(&words)
            .map_err(|why| format!("dsa virtualization fix: {why}\n{USAGE}"))?;
    }
    Ok(Invocation {
        command,
        wait,
        timeout: timeout.unwrap_or(
            if matches!(
                command,
                Command::Start | Command::Install | Command::AndroidRestart
            ) {
                START_TIMEOUT
            } else {
                DEFAULT_TIMEOUT
            },
        ),
        endpoint,
        package,
        file,
        change,
        widgets,
        apps,
        background,
        app_window,
        games,
        gamepads,
        keymap,
        key,
        json,
        progress,
        log_filter,
        dump,
        output,
        wait_first_frame,
        point,
        yes,
        android,
        erase_data,
        no_start,
        if_running,
        watch,
        backup_key,
        key_file,
        delete_backups,
        virtualization,
        lang,
        from_setup,
        account,
        root_approval,
        tap,
        app_screen,
        first_setup,
    })
}

/// Encodes `data` in standard base64, for the previews `dsa widgets list --json` prints.
pub fn base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// A widget on offer as one JSON object.
pub fn provider_json(provider: &WidgetProvider) -> Value {
    json!({
        "provider": provider.provider,
        "package": provider.package_name,
        "label": provider.label,
        "preview_png": base64(&provider.preview_png),
        "min_width_dp": provider.min_width_dp,
        "min_height_dp": provider.min_height_dp,
        "default_width_dp": provider.default_width_dp,
        "default_height_dp": provider.default_height_dp,
        "max_width_dp": provider.max_width_dp,
        "max_height_dp": provider.max_height_dp,
        "resize_mode": provider.resize_mode,
        "needs_configuration": provider.needs_configuration,
        "reconfigurable": provider.reconfigurable,
        "app": provider.app_label,
    })
}

/// An app that offers widgets, with its widgets, as one JSON object.
pub fn widget_app_json(app: &WidgetApp) -> Value {
    json!({
        "package": app.package_name,
        "app": app.app_label,
        "icon_png": base64(&app.icon_png),
        "widgets": app.widgets.iter().map(provider_json).collect::<Vec<_>>(),
    })
}

/// A widget's preview as one JSON object.
pub fn preview_json(preview: &WidgetPreview) -> Value {
    json!({
        "provider": preview.provider,
        "source": preview.source.name(),
        "preview_png": base64(&preview.png),
    })
}

/// What `dsa widgets list --by-app` prints: each app with its widgets, then the ones placed.
pub fn describe_widget_apps(apps: &[WidgetApp], placed: &[Widget]) -> String {
    let mut out = String::new();
    if apps.is_empty() {
        out.push_str("No app in Android offers a widget.\n");
    } else {
        out.push_str("Widgets on offer, by app (dsa widgets add <provider>):\n");
        for app in apps {
            let _ = writeln!(
                out,
                "  {} ({}): {} {}",
                app.app_label,
                app.package_name,
                app.widgets.len(),
                if app.widgets.len() == 1 {
                    "widget"
                } else {
                    "widgets"
                }
            );
            for provider in &app.widgets {
                let _ = writeln!(
                    out,
                    "    {}  {} ({}x{} dp)",
                    provider.provider,
                    provider.label,
                    provider.default_width_dp,
                    provider.default_height_dp
                );
            }
        }
    }
    let placed_part = describe_widgets(&[], placed);
    // The placed widgets, as `dsa widgets list` prints them.
    out.push_str(
        placed_part
            .strip_prefix("No app in Android offers a widget.\n")
            .unwrap_or(&placed_part),
    );
    out
}

/// What `dsa widgets previews` prints: each widget's preview, where it came from and its size.
pub fn describe_previews(previews: &[WidgetPreview]) -> String {
    if previews.is_empty() {
        return "No preview: no such widget is on offer.".into();
    }
    previews
        .iter()
        .map(|preview| {
            if preview.png.is_empty() {
                format!("{}  no preview", preview.provider)
            } else {
                format!(
                    "{}  {} ({} bytes of PNG)",
                    preview.provider,
                    preview.source.name(),
                    preview.png.len()
                )
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A placed widget as one JSON object.
pub fn widget_json(widget: &Widget) -> Value {
    json!({
        "id": widget.widget_id,
        "provider": widget.provider.provider,
        "package": widget.provider.package_name,
        "label": widget.provider.label,
        "app": widget.provider.app_label,
        "placement": {
            "x": widget.placement.x,
            "y": widget.placement.y,
            "width_dp": widget.placement.width_dp,
            "height_dp": widget.placement.height_dp,
            "stack": widget.placement.stack.map(|slot| json!({
                "id": slot.id,
                "order": slot.order,
                "shown": slot.shown,
            })),
        },
    })
}

/// What `dsa widgets list` prints: the widgets on offer, then the ones placed.
pub fn describe_widgets(providers: &[WidgetProvider], placed: &[Widget]) -> String {
    let mut out = String::new();
    if providers.is_empty() {
        out.push_str("No app in Android offers a widget.\n");
    } else {
        out.push_str("Widgets on offer (dsa widgets add <provider>):\n");
        for provider in providers {
            let _ = writeln!(
                out,
                "  {}  {} ({}x{} dp){}",
                provider.provider,
                provider.label,
                provider.default_width_dp,
                provider.default_height_dp,
                match (provider.needs_configuration, provider.reconfigurable) {
                    (true, true) => ", set up when placed and again from its menu",
                    (true, false) => ", set up when placed",
                    (false, true) => ", set up from its menu",
                    (false, false) => "",
                }
            );
        }
    }
    if placed.is_empty() {
        out.push_str("No widget is placed.");
    } else {
        out.push_str("Placed widgets (dsa widgets remove <id>):");
        for widget in placed {
            let _ = write!(
                out,
                "\n  {}  {} ({}) at {},{} {}x{} dp",
                widget.widget_id,
                widget.provider.label,
                widget.provider.provider,
                widget.placement.x,
                widget.placement.y,
                widget.placement.width_dp,
                widget.placement.height_dp
            );
        }
    }
    out
}

/// What `dsa widgets list --if-running` prints when Android is stopped: says so, then lists any
/// widgets still placed on the desktop.
fn describe_widgets_stopped(placed: &[Widget]) -> String {
    let mut out = String::from("Android is not running.");
    if !placed.is_empty() {
        out.push_str("\nPlaced widgets (dsa widgets remove <id>):");
        for widget in placed {
            let _ = write!(
                out,
                "\n  {}  {} ({}) at {},{} {}x{} dp",
                widget.widget_id,
                widget.provider.label,
                widget.provider.provider,
                widget.placement.x,
                widget.placement.y,
                widget.placement.width_dp,
                widget.placement.height_dp
            );
        }
    }
    out
}

/// `dsa widgets`: makes sure Android runs (except for `watch` and `--if-running` queries), then
/// lists, places, watches or removes widgets.
fn widgets(
    invocation: &Invocation,
    mut client: HostApiClient,
    connector: &mut dyn Connector,
) -> Result<String, String> {
    let action = invocation.widgets.clone().unwrap_or(WidgetAction::List);
    // Watching placed widgets follows the service's stream across restarts and needs no running
    // Android.
    if matches!(action, WidgetAction::Watch) {
        let mut stream = client.watch_widgets().map_err(|e| e.to_string())?;
        let stdout = std::io::stdout();
        let mut out = stdout.lock();
        let first = widgets_now_line(stream.current(), invocation.json);
        if !print_line(&mut out, &first) {
            return Ok(String::new());
        }
        loop {
            match stream.next(Duration::from_secs(60)) {
                Ok(Some(event)) => {
                    if let Some(line) = widget_event_line(&event, invocation.json) {
                        if !print_line(&mut out, &line) {
                            return Ok(String::new());
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => return Err(format!("the watch on the widgets ended: {e}")),
            }
        }
    }
    #[cfg(windows)]
    if invocation.endpoint.is_none()
        && matches!(
            action,
            WidgetAction::Add(..) | WidgetAction::Remove(_) | WidgetAction::Settings(_)
        )
    {
        ensure_window_manager()?;
    }
    let mut client = if invocation.if_running {
        client
    } else {
        client
            .ensure_running(OPEN_START_TIMEOUT, || status_watch(&mut *connector), |_| {})
            .map_err(|e| format!("Android did not start: {e}"))?;
        drop(client);
        connect(connector, None, false, Duration::from_secs(10))?
    };
    match action {
        WidgetAction::List => {
            let providers = match client.widget_providers() {
                Ok(providers) => Some(providers),
                Err(ref e) if invocation.if_running && e.is_not_running() => None,
                Err(e) => return Err(e.to_string()),
            };
            let (placed, _) = client.widgets().map_err(|e| e.to_string())?;
            Ok(match providers {
                None => {
                    if invocation.json {
                        json!({
                            "running": false,
                            "providers": [],
                            "widgets": placed.iter().map(widget_json).collect::<Vec<_>>(),
                        })
                        .to_string()
                    } else {
                        describe_widgets_stopped(&placed)
                    }
                }
                Some(providers) => {
                    if invocation.json {
                        json!({
                            "running": true,
                            "providers": providers.iter().map(provider_json).collect::<Vec<_>>(),
                            "widgets": placed.iter().map(widget_json).collect::<Vec<_>>(),
                        })
                        .to_string()
                    } else {
                        describe_widgets(&providers, &placed)
                    }
                }
            })
        }
        WidgetAction::ListByApp => {
            let gallery = match client.widget_gallery() {
                Ok(gallery) => Some(gallery),
                Err(ref e) if invocation.if_running && e.is_not_running() => None,
                Err(e) => return Err(e.to_string()),
            };
            let (placed, _) = client.widgets().map_err(|e| e.to_string())?;
            Ok(match gallery {
                None => {
                    if invocation.json {
                        json!({
                            "running": false,
                            "apps": [],
                            "widgets": placed.iter().map(widget_json).collect::<Vec<_>>(),
                        })
                        .to_string()
                    } else {
                        describe_widgets_stopped(&placed)
                    }
                }
                Some(gallery) => {
                    let apps = group_by_app(&gallery.providers, &gallery.app_icons);
                    if invocation.json {
                        json!({
                            "running": true,
                            "apps": apps.iter().map(widget_app_json).collect::<Vec<_>>(),
                            "widgets": placed.iter().map(widget_json).collect::<Vec<_>>(),
                        })
                        .to_string()
                    } else {
                        describe_widget_apps(&apps, &placed)
                    }
                }
            })
        }
        WidgetAction::Previews(providers) => {
            let previews = match client.widget_previews(&providers) {
                Ok(previews) => previews,
                Err(ref e) if invocation.if_running && e.is_not_running() => {
                    return Ok(if invocation.json {
                        json!({
                            "running": false,
                            "previews": [],
                        })
                        .to_string()
                    } else {
                        "Android is not running.".into()
                    });
                }
                Err(e) => return Err(format!("the widgets' previews were not drawn: {e}")),
            };
            Ok(if invocation.json {
                json!({
                    "running": true,
                    "previews": previews.iter().map(preview_json).collect::<Vec<_>>(),
                })
                .to_string()
            } else {
                describe_previews(&previews)
            })
        }
        WidgetAction::Add(provider, stack_with) => {
            allow_foreground();
            let widget = client
                .add_widget_to_stack(
                    &provider,
                    stack_with,
                    dsa_host_core::host_api::WIDGET_ADD_WAIT + Duration::from_secs(10),
                )
                .map_err(|e| format!("the widget was not placed: {e}"))?;
            Ok(if invocation.json {
                widget_json(&widget).to_string()
            } else {
                format!(
                    "Placed {} (widget {})",
                    if widget.provider.label.is_empty() {
                        &widget.provider.provider
                    } else {
                        &widget.provider.label
                    },
                    widget.widget_id
                )
            })
        }
        WidgetAction::Settings(id) => {
            let widget = client
                .reconfigure_widget(
                    id,
                    dsa_host_core::host_api::WIDGET_ADD_WAIT + Duration::from_secs(10),
                )
                .map_err(|e| format!("the widget's settings did not change it: {e}"))?;
            Ok(if invocation.json {
                widget_json(&widget).to_string()
            } else {
                format!(
                    "Set up {} again (widget {})",
                    if widget.provider.label.is_empty() {
                        &widget.provider.provider
                    } else {
                        &widget.provider.label
                    },
                    widget.widget_id
                )
            })
        }
        WidgetAction::Remove(id) => {
            client.remove_widget(id).map_err(|e| e.to_string())?;
            Ok(if invocation.json {
                json!({ "removed": id }).to_string()
            } else {
                format!("Removed widget {id}")
            })
        }
        WidgetAction::Watch => unreachable!("handled above"),
    }
}

/// Writes one line and flushes it, so a program reading the output sees it at once. False
/// once the output is closed.
fn print_line(out: &mut dyn std::io::Write, line: &str) -> bool {
    writeln!(out, "{line}").is_ok() && out.flush().is_ok()
}

/// The first line `dsa widgets watch` prints: the widgets placed now.
pub fn widgets_now_line(placed: &[Widget], json: bool) -> String {
    if json {
        json!({
            "event": "widgets",
            "widgets": placed.iter().map(widget_json).collect::<Vec<_>>(),
        })
        .to_string()
    } else if placed.is_empty() {
        "No widget is placed.".to_string()
    } else {
        let ids: Vec<String> = placed.iter().map(|w| w.widget_id.to_string()).collect();
        format!("Placed widgets: {}", ids.join(", "))
    }
}

/// The line `dsa widgets watch` prints for a change, or None for one it does not report
/// (a widget's new picture).
pub fn widget_event_line(event: &WidgetEvent, json: bool) -> Option<String> {
    match event {
        WidgetEvent::Placed(widget) => Some(if json {
            json!({ "event": "placed", "widget": widget_json(widget) }).to_string()
        } else {
            format!(
                "Placed widget {} ({})",
                widget.widget_id,
                if widget.provider.label.is_empty() {
                    &widget.provider.provider
                } else {
                    &widget.provider.label
                }
            )
        }),
        WidgetEvent::Removed { widget_id } => Some(if json {
            json!({ "event": "removed", "id": widget_id }).to_string()
        } else {
            format!("Removed widget {widget_id}")
        }),
        WidgetEvent::Frame(_) | WidgetEvent::Listed(_) => None,
    }
}

/// The settings apps' "Run as ARM" switch of `app`, as one JSON object, while ARM translation
/// is on in the running Android (`translation`) or not.
pub fn run_as_arm_json(app: &AppInfo, translation: bool) -> Value {
    let switch = native_abi::run_as_arm(
        app.system_app,
        &app.primary_abi,
        &app.native_libraries,
        translation,
    );
    json!({
        "on": switch.on,
        "available": switch.available(),
        "reason": switch.unavailable.map(|why| why.code()).unwrap_or_default(),
    })
}

/// An installed app as one JSON object. With `icon`, the icon is in it as base64 PNG.
pub fn app_json(app: &AppInfo, icon: bool) -> Value {
    let mut value = json!({
        "package": app.package_name,
        "label": app.label,
        "version_name": app.version_name,
        "version_code": app.version_code,
        "first_install_time_ms": app.first_install_time_ms,
        "last_update_time_ms": app.last_update_time_ms,
        "system_app": app.system_app,
        "app_bytes": app.app_bytes,
        "data_bytes": app.data_bytes,
        "cache_bytes": app.cache_bytes,
        "total_bytes": app.total_bytes(),
        "primary_abi": app.primary_abi,
        "native_abis": app.native_libraries.abis().collect::<Vec<_>>(),
        "root": app.root,
        "shared_user_id": app.shared_user_id,
        "shortcuts": app
            .shortcuts
            .iter()
            .map(|shortcut| shortcut_json(shortcut, icon))
            .collect::<Vec<_>>(),
    });
    if icon {
        value["icon_png"] = Value::String(base64(&app.icon_png));
    }
    value
}

/// One of an app's shortcuts as `dsa apps list` and `info` print it: `id`, `label` (what to
/// show), `long_label`, `in_jump_list` (a static or dynamic one, which the jump list shows),
/// `pinned`, and with icons `icon_png` in base64 (empty for none).
pub fn shortcut_json(shortcut: &dsa_host_core::tasks::AppShortcut, icon: bool) -> Value {
    let mut value = json!({
        "id": shortcut.id,
        "label": shortcut.label(),
        "long_label": shortcut.long_label,
        "in_jump_list": shortcut.in_jump_list(),
        "pinned": shortcut.pinned,
    });
    if icon {
        value["icon_png"] = Value::String(base64(&shortcut.icon_png));
    }
    value
}

/// A size in bytes as people read it: `3.2 MB`.
pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

/// What `dsa apps list` prints: one app a line.
pub fn describe_apps(apps: &[AppInfo]) -> String {
    if apps.is_empty() {
        return "No app is installed in Android.".into();
    }
    let mut out = String::from("Installed apps (dsa apps info <package>):");
    for app in apps {
        let _ = write!(
            out,
            "\n  {}  {}{}  {}{}",
            app.package_name,
            app.label,
            if app.version_name.is_empty() {
                String::new()
            } else {
                format!(" {}", app.version_name)
            },
            human_size(app.total_bytes()),
            if app.system_app { "  (system)" } else { "" }
        );
        if app.primary_abi == native_abi::ARM64 {
            out.push_str("  (runs as ARM)");
        }
    }
    out
}

/// What `dsa apps info` prints.
pub fn describe_app(app: &AppInfo) -> String {
    let date = |ms: u64| {
        if ms == 0 {
            "unknown".to_string()
        } else {
            dsa_host_core::guest_log::utc_time(ms.saturating_mul(1_000_000))
                .chars()
                .take(10)
                .collect()
        }
    };
    [
        format!("{} ({})", app.label, app.package_name),
        format!(
            "Version: {} ({})",
            if app.version_name.is_empty() {
                "unknown"
            } else {
                &app.version_name
            },
            app.version_code
        ),
        format!(
            "Size: {} (app {}, data {}, cache {})",
            human_size(app.total_bytes()),
            human_size(app.app_bytes),
            human_size(app.data_bytes),
            human_size(app.cache_bytes)
        ),
        format!("Installed: {}", date(app.first_install_time_ms)),
        format!("Updated: {}", date(app.last_update_time_ms)),
        if app.system_app {
            "Part of Android: it cannot be uninstalled".to_string()
        } else {
            "Installed by you: dsa apps uninstall removes it".to_string()
        },
        format!(
            "Native code: {}",
            if app.primary_abi.is_empty() {
                "none".to_string()
            } else {
                app.primary_abi.clone()
            }
        ),
        format!("Root: {}", describe_root_level(&app.root)),
    ]
    .join("\n")
}

/// An app's root elevation level as `dsa apps info` says it.
fn describe_root_level(level: &str) -> &'static str {
    match level {
        "off" => "off (su does not exist for it; dsa apps root changes it)",
        "ask" => "ask (each su call waits for an administrator's approval)",
        "remember" => "remember (approved without asking)",
        "unavailable" => "unavailable (root elevation is off for this computer)",
        _ => "unknown (the service did not say)",
    }
}

/// Whether the caller's running Android translates ARM code: its ABI list holds arm64-v8a.
/// False when it cannot be asked.
fn translates_arm64(client: &mut HostApiClient) -> bool {
    client
        .arm_translation()
        .ok()
        .and_then(|status| status.guest)
        .is_some_and(|guest| native_abi::translates_arm64(&guest.abilist))
}

/// `dsa apps`: makes sure Android runs, then lists or describes its apps with their sizes read
/// again, uninstalls one, or opens Android's settings of one (and, on Windows, the window
/// manager that shows them).
fn apps(
    invocation: &Invocation,
    mut client: HostApiClient,
    connector: &mut dyn Connector,
) -> Result<String, String> {
    let action = invocation.apps.clone().unwrap_or(AppsAction::List);
    // A desktop shortcut is made from the list the service keeps, which needs no Android.
    if let AppsAction::DesktopShortcut(package) = &action {
        let apps = client
            .installed_apps()
            .map_err(|e| e.to_string())?
            .unwrap_or_default();
        let app = apps
            .iter()
            .find(|app| &app.package_name == package)
            .ok_or_else(|| {
                format!(
                        "no app of {package} with a launcher entry is installed in Android; dsa apps list shows them (apps only Settings opens, such as System Tracing, have no launcher entry and are not listed)"
                    )
            })?;
        let path = desktop::place_on_desktop(app)?;
        return Ok(if invocation.json {
            json!({ "package": package, "created": true, "path": path.display().to_string() })
                .to_string()
        } else {
            format!(
                "Put a shortcut to {} on the desktop: {}",
                app.label,
                path.display()
            )
        });
    }
    #[cfg(windows)]
    if invocation.endpoint.is_none()
        && matches!(action, AppsAction::Settings(_) | AppsAction::Shortcut(..))
    {
        ensure_window_manager()?;
    }
    let mut client = if invocation.if_running {
        client
    } else {
        client
            .ensure_running(OPEN_START_TIMEOUT, || status_watch(&mut *connector), |_| {})
            .map_err(|e| format!("Android did not start: {e}"))?;
        drop(client);
        connect(connector, None, false, Duration::from_secs(10))?
    };
    match action {
        AppsAction::List => {
            let apps = match client.refreshed_apps() {
                Ok(apps) => apps.unwrap_or_default(),
                Err(ref e) if invocation.if_running && e.is_not_running() => {
                    // The apps as Android last listed them, which the service keeps; their
                    // sizes are not read again until it runs.
                    let apps = client
                        .installed_apps()
                        .map_err(|e| e.to_string())?
                        .unwrap_or_default();
                    let translation = translates_arm64(&mut client);
                    return Ok(if invocation.json {
                        let apps: Vec<Value> = apps
                            .iter()
                            .map(|app| {
                                let mut value = app_json(app, true);
                                value["run_as_arm"] = run_as_arm_json(app, translation);
                                value
                            })
                            .collect();
                        json!({ "running": false, "apps": apps }).to_string()
                    } else if apps.is_empty() {
                        "Android is not running.".into()
                    } else {
                        format!(
                            "Android is not running. The apps as it last listed them:\n{}",
                            describe_apps(&apps)
                        )
                    });
                }
                Err(e) => return Err(e.to_string()),
            };
            let translation = translates_arm64(&mut client);
            Ok(if invocation.json {
                let apps: Vec<Value> = apps
                    .iter()
                    .map(|app| {
                        let mut value = app_json(app, true);
                        value["run_as_arm"] = run_as_arm_json(app, translation);
                        value
                    })
                    .collect();
                json!({ "running": true, "apps": apps }).to_string()
            } else {
                describe_apps(&apps)
            })
        }
        AppsAction::Info(package) => {
            let apps = client
                .refreshed_apps()
                .map_err(|e| e.to_string())?
                .unwrap_or_default();
            let app = apps
                .iter()
                .find(|app| app.package_name == package)
                .ok_or_else(|| {
                    format!(
                        "no app of {package} with a launcher entry is installed in Android; dsa apps list shows them (apps only Settings opens, such as System Tracing, have no launcher entry and are not listed)"
                    )
                })?;
            Ok(if invocation.json {
                let mut value = app_json(app, true);
                value["run_as_arm"] = run_as_arm_json(app, translates_arm64(&mut client));
                value.to_string()
            } else {
                describe_app(app)
            })
        }
        AppsAction::Uninstall(package) => {
            let outcome = client.uninstall_app(&package).map_err(|e| e.to_string())?;
            if !outcome.uninstalled() {
                return Err(format!(
                    "not uninstalled ({}): {}",
                    outcome.status.code(),
                    outcome
                ));
            }
            Ok(if invocation.json {
                json!({
                    "package": outcome.package_name,
                    "uninstalled": true,
                    "status": outcome.status.code(),
                    "message": outcome.message,
                })
                .to_string()
            } else {
                format!("Uninstalled {package}")
            })
        }
        AppsAction::RunAsArm(package, on) => {
            let outcome = client
                .set_run_as_arm(&package, on, invocation.erase_data)
                .map_err(|e| e.to_string())?;
            if !outcome.done() {
                return Err(format!(
                    "not changed ({}): {package}: {outcome}",
                    outcome.status.code()
                ));
            }
            Ok(if invocation.json {
                json!({
                    "package": outcome.package_name,
                    "status": outcome.status.code(),
                    "on": outcome.on,
                    "message": outcome.message,
                })
                .to_string()
            } else if outcome.on {
                format!("{package} runs as ARM now")
            } else {
                format!("{package} runs its x86_64 code now")
            })
        }
        AppsAction::Settings(package) => {
            allow_foreground();
            client
                .open_app_settings(package.as_deref())
                .map_err(|e| e.to_string())?;
            Ok(if invocation.json {
                json!({ "opened": package }).to_string()
            } else {
                match package {
                    Some(package) => format!("Opening the settings of {package}"),
                    None => "Opening the list of apps".into(),
                }
            })
        }
        AppsAction::Root(package, level) => {
            let result = client
                .set_app_root(&package, &level)
                .map_err(|e| e.to_string())?;
            let ok = result.status() == AppRootStatus::Success;
            if !ok {
                return Err(format!(
                    "not changed: {package}: {}",
                    if result.message.is_empty() {
                        "the service refused the change".to_string()
                    } else {
                        result.message.clone()
                    }
                ));
            }
            Ok(if invocation.json {
                json!({
                    "package": result.package_name,
                    "level": result.level,
                })
                .to_string()
            } else {
                format!("{package} may use root: {}", result.level)
            })
        }
        AppsAction::Shortcut(package, id) => {
            client
                .launch_shortcut(&package, &id)
                .map_err(|e| e.to_string())?;
            Ok(if invocation.json {
                json!({ "package": package, "shortcut": id, "started": true }).to_string()
            } else {
                format!("Starting the shortcut {id} of {package}")
            })
        }
        // Answered before Android was started.
        AppsAction::DesktopShortcut(_) => unreachable!("answered above"),
    }
}

/// `dsa background`: lists the apps that run in the background, or opens or stops one. It
/// never starts Android: an app runs in the background only in an Android that runs.
/// What `dsa app-window` prints of one app's window settings.
fn app_window_json(app: &AppWindowSettings) -> Value {
    json!({
        "package": app.package_name,
        "fixed_size": app.fixed_size,
        "start_size": app.start_size_dp.map(|(width, height)| json!([width, height])),
        "dpi_scaling": app.dpi_scaling.name(),
        "default_dpi_scaling": DpiScaling::default_for(&dsa_host_core::GUEST_MODEL, &app.package_name)
            .name(),
        "fullscreen": app.fullscreen.name(),
        "immersive": app.immersive.name(),
        "below_title_bar": starts_below_title_bar(&app.package_name, Some(app)),
        "title_bar_contract": draws_in_title_bar(&app.package_name, Some(app)),
        "keep_focus": app.keep_focus,
        "in_games_list": app.in_games_list,
        "top_edge_reveal": top_edge_reveal_name(app.top_edge_reveal),
    })
}

/// How `dsa app-window` says the app `package` follows its window to a monitor of another
/// scale.
fn describe_dpi_scaling(scaling: DpiScaling, package: &str) -> String {
    match scaling {
        DpiScaling::Auto
            if DpiScaling::default_for(&dsa_host_core::GUEST_MODEL, package)
                == DpiScaling::System =>
        {
            "is scaled by DSA on another monitor (the default for this app, which breaks when \
             its density changes while it runs)"
                .to_string()
        }
        DpiScaling::Auto => "scales its own way on another monitor".to_string(),
        DpiScaling::App => "redraws at another monitor's scale".to_string(),
        DpiScaling::System => "is scaled by DSA on another monitor".to_string(),
        DpiScaling::SystemForced if dsa_host_core::APP_MODEL.forced_density => {
            "is given another monitor's scale without a restart (scaled by DSA instead on an \
             Android image that cannot)"
                .to_string()
        }
        DpiScaling::SystemForced => "is set to system (forced), not available yet: it needs a \
                                     change to Android's framework, and until then it is \
                                     scaled by DSA"
            .to_string(),
    }
}

/// How `dsa app-window` and `dsa settings` say where a full screen shows.
fn describe_full_screen_place(place: FullScreenPlace) -> &'static str {
    match place {
        FullScreenPlace::Default => "as the default for every app",
        FullScreenPlace::Screen => "on the whole screen",
        FullScreenPlace::Window => "inside its window",
    }
}

fn describe_app_window(app: &AppWindowSettings) -> String {
    let size = match app.start_size_dp {
        Some((width, height)) => format!("opens at {width} x {height} dp"),
        None => "opens at the size Android gives it".to_string(),
    };
    let resizable = if app.fixed_size {
        "fixed size"
    } else {
        "resizable"
    };
    let mut line = format!(
        "{}: {resizable}, {size}, {}",
        app.package_name,
        describe_dpi_scaling(app.dpi_scaling, &app.package_name)
    );
    // An app that follows the default for every app says nothing more.
    if app.fullscreen != FullScreenPlace::Default {
        line.push_str(&format!(
            ", full screen {}",
            describe_full_screen_place(app.fullscreen)
        ));
    }
    if app.immersive != FullScreenPlace::Default {
        line.push_str(&format!(
            ", bars hidden {}",
            describe_full_screen_place(app.immersive)
        ));
    }
    // The unified title bar is the default and says nothing.
    if starts_below_title_bar(&app.package_name, Some(app)) {
        line.push_str(", starts below the title bar");
    }
    // Where the app's top bar goes is said when it draws in the title bar, and for an app on
    // the built-in list either way.
    let draws = draws_in_title_bar(&app.package_name, Some(app));
    let by_default = TITLE_BAR_CONTRACT_BY_DEFAULT.contains(&app.package_name.as_str());
    if draws {
        line.push_str(", draws its top bar in the title bar");
    } else if by_default {
        line.push_str(", keeps its top bar below the title bar");
    }
    if app.keep_focus {
        line.push_str(", keeps its focus while another app's window has it");
    }
    // An app that follows the choice for every app says nothing more.
    match app.top_edge_reveal {
        Some(true) => line.push_str(", full screen title bar at the top edge"),
        Some(false) => line.push_str(", no full screen title bar at the top edge"),
        None => {}
    }
    line
}

fn app_window(invocation: &Invocation, mut client: HostApiClient) -> Result<String, String> {
    let action = invocation
        .app_window
        .clone()
        .unwrap_or(AppWindowAction::List);
    let windows = client.app_windows().map_err(|e| e.to_string())?;
    let every_app: FullScreenDefaults = windows.defaults;
    let apps = windows.apps;
    let defaults = |package: &str| AppWindowSettings {
        package_name: package.to_string(),
        ..AppWindowSettings::default()
    };
    let shown: Vec<AppWindowSettings> = match action {
        AppWindowAction::List => apps,
        AppWindowAction::Show(package) => vec![apps
            .into_iter()
            .find(|app| app.package_name == package)
            .unwrap_or_else(|| defaults(&package))],
        AppWindowAction::Reset(package) => {
            client
                .set_app_window_settings(&defaults(&package))
                .map_err(|e| e.to_string())?;
            vec![defaults(&package)]
        }
        AppWindowAction::Set {
            package,
            fixed_size,
            start_size,
            dpi_scaling,
            fullscreen,
            immersive,
            below_title_bar,
            title_bar_contract,
            keep_focus,
            top_edge_reveal,
        } => {
            let current = apps
                .into_iter()
                .find(|app| app.package_name == package)
                .unwrap_or_else(|| defaults(&package));
            let wanted = AppWindowSettings {
                fixed_size: fixed_size.unwrap_or(current.fixed_size),
                start_size_dp: start_size.unwrap_or(current.start_size_dp),
                dpi_scaling: dpi_scaling.unwrap_or(current.dpi_scaling),
                fullscreen: fullscreen.unwrap_or(current.fullscreen),
                immersive: immersive.unwrap_or(current.immersive),
                below_title_bar: below_title_bar.or(current.below_title_bar),
                title_bar_contract: title_bar_contract.or(current.title_bar_contract),
                keep_focus: keep_focus.unwrap_or(current.keep_focus),
                top_edge_reveal: top_edge_reveal.unwrap_or(current.top_edge_reveal),
                ..current
            };
            let now = client
                .set_app_window_settings(&wanted)
                .map_err(|e| e.to_string())?;
            vec![now
                .into_iter()
                .find(|app| app.package_name == package)
                .unwrap_or_else(|| defaults(&package))]
        }
    };
    Ok(if invocation.json {
        json!({
            "apps": shown.iter().map(app_window_json).collect::<Vec<_>>(),
            "system_forced_available": dsa_host_core::APP_MODEL.forced_density,
            // The apps whose auto is system, so a settings app can say so of an app that has
            // no entry here.
            "system_scaled_by_default": SYSTEM_SCALED_BY_DEFAULT,
            // The apps that start below the title bar without the user's saying so.
            "below_title_bar_by_default": BELOW_TITLE_BAR_BY_DEFAULT,
            // The apps that draw in the title bar without the user's saying so.
            "title_bar_contract_by_default": TITLE_BAR_CONTRACT_BY_DEFAULT,
            "defaults": {
                "fullscreen": every_app.fullscreen.name(),
                "immersive": every_app.immersive.name(),
                "top_edge_reveal": every_app.top_edge_reveal,
            },
        })
        .to_string()
    } else if shown.is_empty() {
        "No app has window settings of its own".to_string()
    } else {
        shown
            .iter()
            .map(describe_app_window)
            .collect::<Vec<_>>()
            .join("\n")
    })
}

/// `dsa games`: the Games page's list (the installed games and the apps the user added, games
/// first) with whether each keeps its focus; or turns that on or off for the apps named, or for
/// every app of the list (Select all); adds apps to the list or takes them off; lists what Add
/// app offers; or follows the list as the installed apps change. It never starts Android: the
/// list is the one the service keeps. What the list holds is worked out in
/// [`dsa_host_core::games`].
fn games(
    invocation: &Invocation,
    mut client: HostApiClient,
    connector: &mut dyn Connector,
) -> Result<String, String> {
    use dsa_host_core::games::{
        addable_apps, game_apps, select_all_turns_on, with_added, with_keep_focus, without,
    };
    let action = invocation.games.clone().unwrap_or(GamesAction::List);
    if action == GamesAction::Watch {
        return watch_games(invocation, client, connector);
    }
    let installed = client
        .installed_apps()
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let mut windows = client.app_windows().map_err(|e| e.to_string())?.apps;
    let mut save =
        |wanted: AppWindowSettings, windows: &mut Vec<AppWindowSettings>| -> Result<(), String> {
            *windows = client
                .set_app_window_settings(&wanted)
                .map_err(|e| e.to_string())?;
            Ok(())
        };
    match action {
        GamesAction::List | GamesAction::Watch => {}
        GamesAction::KeepFocus(on, packages) => {
            for package in &packages {
                let wanted = with_keep_focus(&installed, &windows, package, on);
                save(wanted, &mut windows)?;
            }
        }
        GamesAction::SelectAll => {
            let list = game_apps(&installed, &windows);
            let on = select_all_turns_on(&list);
            for app in &list {
                let wanted = with_keep_focus(&installed, &windows, &app.package_name, on);
                save(wanted, &mut windows)?;
            }
        }
        GamesAction::Add(packages) => {
            for package in &packages {
                let wanted = with_added(&installed, &windows, package)?;
                save(wanted, &mut windows)?;
            }
        }
        GamesAction::Remove(packages) => {
            for package in &packages {
                let wanted = without(&installed, &windows, package)?;
                save(wanted, &mut windows)?;
            }
        }
        GamesAction::Addable => {
            let offered = addable_apps(&installed, &windows);
            return Ok(if invocation.json {
                games_json(&offered).to_string()
            } else if offered.is_empty() {
                "Every installed app is on the list already".to_string()
            } else {
                games_text(&offered)
            });
        }
    }
    let list = game_apps(&installed, &windows);
    Ok(if invocation.json {
        games_json(&list).to_string()
    } else if list.is_empty() {
        "No game is installed in Android, and no app is added; dsa games add puts one on the list"
            .to_string()
    } else {
        games_text(&list)
    })
}

/// `dsa games watch`: prints the list, then prints it again each time the installed apps
/// change it, as the service tells the watchers of the tasks. The window settings are read
/// once at the start and again with each change of the installed apps, so an app another
/// client added in between is listed as it is. Nothing is asked of the service otherwise.
fn watch_games(
    invocation: &Invocation,
    client: HostApiClient,
    connector: &mut dyn Connector,
) -> Result<String, String> {
    use dsa_host_core::games::game_apps;
    let mut stream = client.watch_tasks().map_err(|e| e.to_string())?;
    let read_windows = |connector: &mut dyn Connector| -> Result<Vec<AppWindowSettings>, String> {
        connect(connector, None, false, Duration::from_secs(10))?
            .app_windows()
            .map(|windows| windows.apps)
            .map_err(|e| e.to_string())
    };
    let mut installed = stream.current().installed.clone().unwrap_or_default();
    let mut shown = game_apps(&installed, &read_windows(connector)?);
    let line = |list: &[dsa_host_core::games::GameApp]| {
        if invocation.json {
            games_json(list).to_string()
        } else if list.is_empty() {
            "No game is installed in Android, and no app is added".to_string()
        } else {
            games_text(list)
        }
    };
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    if !print_line(&mut out, &line(&shown)) {
        return Ok(String::new());
    }
    loop {
        match stream.next(Duration::from_secs(60)) {
            Ok(Some(dsa_host_core::tasks::TaskEvent::Installed(apps))) => {
                if apps == installed {
                    continue;
                }
                installed = apps;
                let list = game_apps(&installed, &read_windows(connector)?);
                if list != shown {
                    shown = list;
                    if !print_line(&mut out, &line(&shown)) {
                        return Ok(String::new());
                    }
                }
            }
            Ok(_) => {}
            Err(e) => return Err(format!("the watch on the installed apps ended: {e}")),
        }
    }
}

/// What `dsa games --json` prints of `list`.
fn games_json(list: &[dsa_host_core::games::GameApp]) -> Value {
    let apps: Vec<Value> = list
        .iter()
        .map(|app| {
            json!({
                "package": app.package_name,
                "label": app.label,
                "game": app.game,
                "added": app.added,
                "removable": app.removable(),
                "keep_focus": app.keep_focus,
                "icon_png": base64(&app.icon_png),
            })
        })
        .collect();
    json!({ "apps": apps })
}

/// What `dsa games` prints of `list`, one app a line.
fn games_text(list: &[dsa_host_core::games::GameApp]) -> String {
    list.iter()
        .map(|app| {
            format!(
                "{} ({}){}: keep focus {}",
                app.label,
                app.package_name,
                if app.game {
                    ", a game"
                } else if app.added {
                    ", added"
                } else {
                    ""
                },
                if app.keep_focus { "on" } else { "off" }
            )
        })
        .collect::<Vec<_>>()
        .join(
            "
",
        )
}

fn background(invocation: &Invocation, mut client: HostApiClient) -> Result<String, String> {
    match invocation
        .background
        .clone()
        .unwrap_or(BackgroundAction::List)
    {
        BackgroundAction::List => {
            let (apps, media) = client.background_apps().map_err(|e| e.to_string())?;
            Ok(if invocation.json {
                json!({
                    "apps": apps.iter().map(background_app_json).collect::<Vec<_>>(),
                    "media": media.iter().map(media_json).collect::<Vec<_>>(),
                })
                .to_string()
            } else {
                describe_background(&apps, &media)
            })
        }
        BackgroundAction::Open(package) => {
            allow_foreground();
            client
                .act_on_background(&package, BackgroundCommand::Open)
                .map_err(|e| e.to_string())?;
            Ok(if invocation.json {
                json!({ "opened": package }).to_string()
            } else {
                format!("Opening {package}")
            })
        }
        BackgroundAction::Stop(package) => {
            client
                .act_on_background(&package, BackgroundCommand::Stop)
                .map_err(|e| e.to_string())?;
            Ok(if invocation.json {
                json!({ "stopped": package }).to_string()
            } else {
                format!("Stopped {package}")
            })
        }
    }
}

/// An app that runs in the background as one JSON object.
pub fn background_app_json(app: &BackgroundApp) -> Value {
    json!({
        "package": app.package_name,
        "label": app.app_label,
        "title": app.title,
        "text": app.text,
        "actions": app.actions,
        "icon_png": base64(&app.icon_png),
    })
}

/// A media session as one JSON object.
pub fn media_json(session: &MediaSession) -> Value {
    json!({
        "package": session.package_name,
        "label": session.app_label,
        "title": session.title,
        "artist": session.artist,
        "album": session.album,
        "playback": match session.playback {
            Playback::Playing => "playing",
            Playback::Paused => "paused",
            Playback::Stopped => "stopped",
        },
    })
}

/// The apps that run in the background, one per line, and the media sessions.
pub fn describe_background(apps: &[BackgroundApp], media: &[MediaSession]) -> String {
    if apps.is_empty() && media.is_empty() {
        return "No app runs in the background.".into();
    }
    let mut lines = Vec::new();
    for app in apps {
        let name = if app.app_label.is_empty() {
            &app.package_name
        } else {
            &app.app_label
        };
        let mut line = format!("{name} ({})", app.package_name);
        if !app.title.is_empty() {
            let _ = write!(line, ": {}", app.title);
        }
        if !app.text.is_empty() {
            let _ = write!(line, " - {}", app.text);
        }
        lines.push(line);
    }
    for session in media {
        let state = match session.playback {
            Playback::Playing => "playing",
            Playback::Paused => "paused",
            Playback::Stopped => "stopped",
        };
        lines.push(format!(
            "Media of {}: {} {} ({state})",
            session.package_name, session.title, session.artist
        ));
    }
    lines.join("\n")
}

/// The name of `phase` as `dsa status --json` writes it, such as `stopping_android`.
fn phase_name(phase: ProgramPhase) -> &'static str {
    match phase {
        ProgramPhase::Downloading => "downloading",
        ProgramPhase::StoppingGuest => "stopping_android",
        ProgramPhase::Installing => "installing",
        ProgramPhase::Restarting => "restarting",
        ProgramPhase::Applied => "applied",
        ProgramPhase::Failed => "failed",
    }
}

/// `status` as one JSON object.
pub fn status_json(status: &Status) -> Value {
    json!({
        "state": status.state.to_string(),
        // The settings apps' first status card button, decided once in core.
        "start_button": dsa_host_core::start_button::start_button(status.state, None).as_str(),
        "last_reason": status.last_reason,
        // When the last reason is that virtualization is off: the causes to name, decided
        // once in core (only those the host found, or all three when it could not tell), so
        // every settings app names the same ones. Null for any other reason.
        "virtualization_causes": status
            .last_reason
            .as_deref()
            .and_then(dsa_host_core::host_virtualization::causes_in_reason)
            .map(|causes| causes.iter().map(|cause| cause.as_str()).collect::<Vec<_>>()),
        // Of those, the ones [Fix and restart] may change, decided once in core: only causes
        // the host read as off that software can change, never a guess. Empty when there is
        // none (the settings apps then show no button); null for any other reason.
        "virtualization_fixes": status
            .last_reason
            .as_deref()
            .filter(|reason| dsa_host_core::start_failure::virtualization_off(reason))
            .map(|reason| {
                dsa_host_core::virtualization_fix::fixes_in_reason(reason)
                    .iter()
                    .map(|cause| cause.as_str())
                    .collect::<Vec<_>>()
            }),
        "update_notice": status.update_notice,
        "problem": status.problem,
        "program_update": status.program_update.as_ref().map(|progress| json!({
            "phase": phase_name(progress.phase),
            "version": progress.version,
            "in_progress": progress.phase.in_progress(),
        })),
    })
}

/// The settings as one JSON object.
pub fn settings_json(report: &SettingsReport) -> Value {
    let mut settings = settings_json_fields(report);
    // Set apart from the rest, as one object of every field is past what the json! macro
    // expands.
    settings["root_approval"] = Value::from(report.root_approval.as_str());
    settings["root_approver_unrecorded"] = Value::from(report.root_approver_unrecorded);
    settings["install_policy"] = Value::from(report.install.policy.mode.code());
    settings["install_allowlist"] = Value::from(report.install.policy.allowlist_text());
    settings["managed"] = Value::from(report.install.managed.clone());
    settings["alternative_stores_allowed"] = Value::from(report.install.alternative_stores_allowed);
    settings["google_play_allowed"] = Value::from(report.install.google_play_allowed);
    settings["start_at_sign_in"] = Value::from(report.settings.start_at_sign_in);
    settings["cellular"] = Value::from(report.settings.android().cellular);
    let state = |(folder, state): &(String, FolderState)| json!({"folder": folder, "state": state.as_str()});
    settings["shared_folder_states"] = report.folder_states.iter().map(state).collect();
    settings
}

fn settings_json_fields(report: &SettingsReport) -> Value {
    json!({
        "render_gpu": report.settings.render_gpu,
        "vulkan_driver": report.settings.vulkan_driver,
        "graphics_state": report.graphics.as_str(),
        "graphics_detail": report.graphics.detail(),
        "freeze": report.settings.freeze,
        "links_in_android": report.settings.android().links_in_android,
        "clipboard": report.settings.clipboard,
        "program_updates": report.settings.program_updates,
        "prerelease_updates": report.settings.prerelease_updates,
        "image_updates": report.settings.image_updates,
        "input_trace": report.settings.input_trace,
        "resize_trace": report.settings.resize_trace,
        "root_elevation": report.settings.android().root_elevation,
        "adb_shell_root": report.adb_shell_root,
        "memory_limit_mb": report.settings.memory_limit_mb,
        "developer_mode": report.settings.android().developer_mode,
        "adb_port": report.settings.android().adb_port,
        "adb_address": adb_address(&report.settings),
        "adb_auto_connect": report.settings.android().adb_auto_connect,
        "adb_auto_connect_state": report.adb_auto_connect_state.as_str(),
        "arm_translation": report.settings.android().arm_translation,
        "stop_without_asking": report.settings.stop_without_asking,
        "file_sharing": report.settings.file_sharing,
        "shared_folders": report.settings.shared_folders,
        "touch_gestures_off": report.settings.touch_gestures_off,
        "app_fullscreen": report.settings.app_full_screen.fullscreen.name(),
        "app_immersive": report.settings.app_full_screen.immersive.name(),
        "app_top_edge_reveal": report.settings.app_full_screen.top_edge_reveal,
        "image_auto_restart": report.settings.image_auto_restart,
        "host_certificates": report.settings.host_certificates,
        "imported_certificates": report.imported_certificates.iter().map(|certificate| json!({
            "subject": certificate.subject,
            "issuer": certificate.issuer,
            "source": certificate.source,
            "location": certificate.location,
            "sha256": certificate.sha256,
            "not_after": certificate.not_after,
        })).collect::<Vec<_>>(),
        "touch_gestures_state": report.touch_gestures.as_str(),
        "touch_gestures_problem": report.touch_gestures.problem(),
        "network": network_json(report.network.as_ref()),
        "program_updates_available": report.facts.program_updates_available,
        "update_channel_available": report.facts.update_channel_available,
        "image_updates_available": report.facts.image_updates_available,
        "version": report.facts.version,
        "log_dir": report.facts.log_dir,
        "android_version": report.facts.guest_version,
    })
}

/// Where a root certificate the service found was, in words.
pub fn describe_certificate_source(source: &str, location: &str) -> String {
    use dsa_host_core::host_certificates::source;
    let store = match source {
        source::MACHINE => "this computer's trusted root store",
        source::MACHINE_GROUP_POLICY => "this computer's group policy",
        source::MACHINE_ENTERPRISE => "this computer's enterprise roots",
        source::USER => "your own trusted roots",
        source::USER_GROUP_POLICY => "your group policy",
        source::ADMIN => "the administrator's trust settings",
        source::SYSTEM => "the system's certificate store",
        other => other,
    };
    if location.is_empty() {
        store.to_string()
    } else {
        format!("{store}, {location}")
    }
}

/// What connects the host, as `--json` names it and in words. Empty when nobody can say.
fn connection_words(kind: HostConnectionKind) -> (&'static str, &'static str) {
    match kind {
        HostConnectionKind::Unspecified => ("", ""),
        HostConnectionKind::None => ("none", "none"),
        HostConnectionKind::Wired => ("ethernet", "Ethernet"),
        HostConnectionKind::Wifi => ("wifi", "Wi-Fi"),
        HostConnectionKind::Cellular => ("cellular", "cellular"),
    }
}

/// The network as one JSON object (`mode`, `connection`, `addresses`, `dns_servers`, `gateway`,
/// `problem`, `dns_resolver`, `listening_ports`, and `ports`: those that can be opened at the
/// host's localhost, by app), or null from a service that does not report it.
pub fn network_json(network: Option<&NetworkStatus>) -> Value {
    match network {
        Some(network) => json!({
            "mode": network.mode,
            "connection": connection_words(network.connection).0,
            "addresses": network.addresses,
            "dns_servers": network.dns_servers,
            "gateway": network.gateway,
            "problem": network.problem,
            "dns_resolver": network.dns_resolver,
            "listening_ports": network.listening_ports,
            "ports": network.ports.iter().map(|it| json!({
                "port": it.port,
                "udp": it.udp,
                "owner": it.owner,
                "name": it.name,
                "listening": it.listening,
                "open": it.open,
                "host_port": it.host_port,
                "taken": it.taken,
                "shared": it.shared,
                "changeable": it.changeable,
            })).collect::<Vec<_>>(),
        }),
        None => Value::Null,
    }
}

/// The network, one fact per line.
pub fn describe_network(report: &SettingsReport) -> String {
    let Some(network) = &report.network else {
        return "This service does not report the network; update it.".into();
    };
    let mode = match network.mode.as_str() {
        NetworkStatus::HOST => "this computer's own",
        NetworkStatus::OFF => "none (Android is not running)",
        other => other,
    };
    let list = |items: &[String]| {
        if items.is_empty() {
            "none".to_string()
        } else {
            items.join(", ")
        }
    };
    let mut lines = vec![format!("Network: {mode}")];
    if network.mode != NetworkStatus::OFF {
        let connection = connection_words(network.connection).1;
        if !connection.is_empty() {
            lines.push(format!("Connection: {connection}"));
        }
        lines.push(format!("Addresses: {}", list(&network.addresses)));
        lines.push(match network.dns_resolver.as_str() {
            NetworkStatus::DNS_HOST => "DNS: answered by this computer's resolver".to_string(),
            _ => format!("DNS servers: {}", list(&network.dns_servers)),
        });
        if !network.gateway.is_empty() {
            lines.push(format!("Gateway: {}", network.gateway));
        }
        if network.mode == NetworkStatus::HOST {
            let of_udp = (network.ports.iter()).filter(|it| it.listening && it.udp);
            let mut of_udp: Vec<u32> = of_udp.map(|it| it.port).collect();
            of_udp.sort_unstable();
            of_udp.dedup();
            let ports: Vec<String> = (network.listening_ports.iter())
                .map(ToString::to_string)
                .chain(of_udp.iter().map(|port| format!("{port}/udp")))
                .collect();
            lines.push(format!("Ports apps listen on: {}", list(&ports)));
        }
    }
    if let Some(problem) = &network.problem {
        lines.push(format!("Problem: {problem}"));
    }
    lines.join("\n")
}

/// Where adb auto-connect stands, in words.
pub fn describe_auto_connect(
    state: dsa_host_core::adb_discovery::AutoConnectState,
) -> &'static str {
    use dsa_host_core::adb_discovery::AutoConnectState;
    match state {
        AutoConnectState::Off => "not watching the adb server",
        AutoConnectState::WaitingForServer => "waiting for an adb server on this computer",
        AutoConnectState::WaitingForAndroid => "waiting for Android to answer adb",
        AutoConnectState::Attached => "adb lists DSA",
        AutoConnectState::Detached => {
            "you ran adb disconnect; DSA is attached again when the adb server restarts"
        }
    }
}

/// A line for each shared folder that Android does not show yet, or nothing.
fn describe_folder_states(states: &[(String, FolderState)]) -> String {
    let line = |(folder, state): &(String, FolderState)| {
        let why = match state {
            FolderState::Shared => return None,
            FolderState::Waiting => "waiting for access to it",
            FolderState::Refused => {
                "this computer's privacy settings keep DSA out of it, so Android does not show it"
            }
        };
        Some(format!("\n  {folder}: {why}"))
    };
    states.iter().filter_map(line).collect()
}

/// Whether the window manager can turn the host's touch gestures off, in words.
pub fn describe_touch_gestures(state: &TouchGesturesState) -> String {
    match state {
        TouchGesturesState::Unknown => "the window manager has not said yet".to_string(),
        TouchGesturesState::Unsupported => "this computer has no such gestures".to_string(),
        TouchGesturesState::Available => {
            "the window manager turns them off while a DSA app window is in front".to_string()
        }
        TouchGesturesState::Failed(problem) => format!(
            "cannot be used: Windows refused ({problem}); change them in Windows Settings, \
             Bluetooth & devices, Touch (ms-settings:devices-touch)"
        ),
    }
}

/// The address `adb connect` takes in developer mode.
pub fn adb_address(settings: &dsa_host_core::settings::Settings) -> String {
    format!("127.0.0.1:{}", settings.android().adb_port)
}

fn on_off(value: bool) -> &'static str {
    if value {
        "on"
    } else {
        "off"
    }
}

/// A wait in words: `5 minutes`, `90 seconds`, `1 hour`.
/// What a data reset erases, as the command line and the settings app say it.
pub const RESET_DATA_WARNING: &str = "Resetting erases every app you installed in Android, \
     the accounts you signed in to and the data of every app. Android stops, and its next \
     start is as it was first installed. The Android image and DSA's settings stay. This \
     cannot be undone.";

/// `dsa reset-data`.
fn reset_data(invocation: &Invocation, client: &mut HostApiClient) -> Result<String, String> {
    if !invocation.yes {
        return Err(format!(
            "{RESET_DATA_WARNING}\nRun dsa reset-data --yes to reset."
        ));
    }
    client.reset_data().map_err(|e| e.to_string())?;
    Ok(if invocation.json {
        json!({ "reset": true }).to_string()
    } else {
        "Android's data was reset; the next start boots Android as it was first installed"
            .to_string()
    })
}

/// `dsa backup`: where the backup stands, backing up and restoring, and its recovery key.
fn backup(
    invocation: &Invocation,
    client: &mut HostApiClient,
    connector: &mut dyn Connector,
) -> Result<String, String> {
    let report = match invocation.command {
        Command::BackupKeyExport => {
            let file = invocation.key_file.as_deref().unwrap_or_default();
            let data = client.export_keys().map_err(|e| e.to_string())?;
            std::fs::write(file, data).map_err(|e| format!("writing {file}: {e}"))?;
            return Ok(if invocation.json {
                json!({ "file": file }).to_string()
            } else {
                format!(
                    "Wrote the key backup to {file}. Your recovery key (dsa backup key show) \
                     opens it on another computer (dsa backup key restore)."
                )
            });
        }
        Command::BackupKeyRestore => {
            let file = invocation.key_file.as_deref().unwrap_or_default();
            let key = invocation.backup_key.as_deref().unwrap_or_default();
            let data = std::fs::read(file).map_err(|e| format!("reading {file}: {e}"))?;
            client.import_keys(key, &data).map_err(|e| e.to_string())?;
            return Ok(if invocation.json {
                json!({ "restored": true }).to_string()
            } else {
                "The keys are restored; Android opens its data with them at its next start".into()
            });
        }
        Command::BackupKeyShow => {
            let key = client.backup_recovery_key().map_err(|e| e.to_string())?;
            return Ok(if invocation.json {
                json!({ "recovery_key": key }).to_string()
            } else {
                format!(
                    "Recovery key: {key}\nWrite it down and keep it safe. With it, the backup \
                     folder can be restored on another computer (dsa backup key import)."
                )
            });
        }
        Command::BackupKeyImport => {
            let key = invocation.backup_key.as_deref().unwrap_or_default();
            client
                .set_backup_recovery_key(key)
                .map_err(|e| e.to_string())?
        }
        Command::BackupNow | Command::BackupRestore => {
            start_for_gapps(invocation, client, connector)?;
            if invocation.command == Command::BackupNow {
                client.backup_now()
            } else {
                client.restore_backup()
            }
            .map_err(|e| e.to_string())?
        }
        Command::BackupOn | Command::BackupOff => client
            .set_backup(
                invocation.command == Command::BackupOn,
                invocation.delete_backups,
            )
            .map_err(|e| e.to_string())?,
        _ => client.backup().map_err(|e| e.to_string())?,
    };
    // How KeyMint's root key is sealed, from a service that says.
    let keymint = client.key_protection().ok();
    Ok(if invocation.json {
        backup_json(&report, keymint.as_ref()).to_string()
    } else {
        let mut text = describe_backup(invocation.command, &report);
        if invocation.command == Command::BackupStatus {
            if let Some(keymint) = &keymint {
                text.push('\n');
                text.push_str(&describe_keymint_key(keymint));
            }
        }
        text
    })
}

/// The JSON `dsa backup --json` prints, with how KeyMint's root key is sealed when the service
/// said.
pub fn backup_json(
    report: &dsa_host_core::backup::BackupReport,
    keymint: Option<&KeyMintKeyState>,
) -> Value {
    json!({
        "enabled": report.enabled,
        "available": report.available,
        "problem": report.problem,
        "folder": report.folder.display().to_string(),
        "last_backup_unix_ms": report.last_backup_ms,
        "last_restore_unix_ms": report.last_restore_ms,
        "packages": report.packages,
        "size": report.size,
        "last_error": report.last_error,
        "succeeded": report.succeeded,
        "failed": report.failed,
        "installed": report.installed,
        "keymint_key": keymint.map(keymint_key_json),
    })
}

/// How KeyMint's root key is sealed, as `dsa status --json` and `dsa backup --json` print it.
pub fn keymint_key_json(state: &KeyMintKeyState) -> Value {
    let protection = state.protection.clone().unwrap_or_default();
    json!({
        "kept": state.protection.is_some(),
        "sealed_by": protection.sealed_by,
        "hardware": protection.hardware,
        "description": protection.description,
        "fallback_reason": protection.fallback_reason,
        "problem": state.problem,
    })
}

/// How KeyMint's root key is sealed, in words.
pub fn describe_keymint_key(state: &KeyMintKeyState) -> String {
    let mut line = match &state.protection {
        None => {
            "Android's key protection: no root key yet (made when Android first starts)".to_string()
        }
        Some(protection) if protection.hardware => format!(
            "Android's key protection: sealed by {}",
            protection.description
        ),
        Some(protection) => format!(
            "Android's key protection: kept by {} only{}",
            protection.description,
            if protection.fallback_reason.is_empty() {
                String::new()
            } else {
                format!(" ({})", protection.fallback_reason)
            }
        ),
    };
    if !state.problem.is_empty() {
        let _ = write!(line, "\nAndroid's key problem: {}", state.problem);
    }
    line
}

/// When, in words: `never`, or the UTC date and time.
fn when(unix_ms: i64) -> String {
    if unix_ms <= 0 {
        return "never".into();
    }
    let secs = unix_ms / 1000;
    let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Days to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        rest / 3600,
        rest % 3600 / 60
    )
}

/// `dsa backup` in words.
pub fn describe_backup(command: Command, report: &dsa_host_core::backup::BackupReport) -> String {
    let mut lines = Vec::new();
    match command {
        Command::BackupNow => lines.push(format!(
            "Backed up {} apps{}",
            report.succeeded,
            if report.failed > 0 {
                format!("; {} could not be backed up", report.failed)
            } else {
                String::new()
            }
        )),
        Command::BackupRestore => lines.push(format!(
            "Restored the data of {} apps and installed {} apps{}",
            report.succeeded,
            report.installed,
            if report.failed > 0 {
                format!("; {} could not be restored", report.failed)
            } else {
                String::new()
            }
        )),
        Command::BackupKeyImport => {
            lines.push("The recovery key is kept; the backup folder is read with it".into())
        }
        Command::BackupOn => lines.push(
            "Backup is on: Android backs the apps' data up to this computer, which keeps a \
             second copy of it, encrypted"
                .into(),
        ),
        Command::BackupOff if report.packages > 0 => lines.push(format!(
            "Backup is off. The backups of {} apps ({} MiB) are still kept in {}; delete them \
             with dsa backup off --delete-backups",
            report.packages,
            report.size / (1024 * 1024),
            report.folder.display()
        )),
        Command::BackupOff => lines.push("Backup is off; no backups are kept".into()),
        _ => {}
    }
    if !report.enabled {
        if command != Command::BackupOff {
            lines.push(
                "Backup: off (turn it on with dsa backup on; it keeps a second copy of the \
                 apps' user data on this computer)"
                    .into(),
            );
        }
    } else if !report.available {
        lines.push(format!("Backup: on, but unavailable ({})", report.problem));
    } else {
        lines.push("Backup: on".into());
    }
    lines.push(format!("Folder: {}", report.folder.display()));
    lines.push(format!("Last backup: {}", when(report.last_backup_ms)));
    lines.push(format!(
        "Apps: {} ({} MiB before encryption)",
        report.packages,
        report.size / (1024 * 1024)
    ));
    if report.last_restore_ms > 0 {
        lines.push(format!("Last restore: {}", when(report.last_restore_ms)));
    }
    if !report.last_error.is_empty() {
        lines.push(format!("Last problem: {}", report.last_error));
    }
    lines.join("\n")
}

/// What moving to an older Android major erases, as the command line and the settings app
/// say it.
pub const OLDER_ANDROID_WARNING: &str = "Android cannot read data a newer version wrote, so \
     moving to an older Android version erases the Android data of every user of this \
     computer: every app they installed, the accounts they signed in to and the data of every \
     app. Each user's Android starts as it was first installed. DSA's settings stay. This \
     cannot be undone.";

/// The version report as JSON, for `dsa android version --json` and the settings app.
pub fn android_versions_json(report: &VersionReport) -> Value {
    json!({
        "version": report.version,
        "android_major": report.android_major,
        "build": report.build,
        "build_id": report.build_id,
        "security_patch": report.security_patch,
        "channel": match report.channel {
            Channel::Latest => "latest".to_string(),
            Channel::Major(major) => major.to_string(),
        },
        "supported_majors": report.supported_majors,
        "target_major": report.target_major,
        "on_trial": report.on_trial,
        "notice": report.notice,
        "restart_pending": report.restart_pending,
    })
}

/// The version report in words.
pub fn android_versions_text(report: &VersionReport) -> String {
    let mut lines = vec![if report.has_image() {
        format!(
            "Android {} ({}), build {}, security patch {}",
            report.android_major,
            report.version,
            report.build_id.as_deref().unwrap_or("unknown"),
            report.security_patch.as_deref().unwrap_or("unknown"),
        )
    } else {
        "No Android image is installed".to_string()
    }];
    lines.push(match report.channel {
        Channel::Latest => format!(
            "Follows: the newest supported version (Android {})",
            report.target_major
        ),
        Channel::Major(major) => format!("Follows: Android {major}"),
    });
    let supported: Vec<String> = report
        .supported_majors
        .iter()
        .map(|m| m.to_string())
        .collect();
    lines.push(format!("Supported: Android {}", supported.join(", ")));
    if report.target_major != report.android_major {
        lines.push(format!(
            "Moving to Android {}: it is used once its image is downloaded and Android starts \
             again",
            report.target_major
        ));
    } else if report.on_trial {
        lines.push(format!(
            "On trial: Android {}, kept once Android has finished starting from it",
            report.version
        ));
    }
    if let Some(notice) = &report.notice {
        lines.push(format!("Update: {notice}"));
    }
    if let Some(version) = &report.restart_pending {
        lines.push(format!(
            "Android {version} is downloaded and waits for Android to restart; dsa android \
             restart applies it now"
        ));
    }
    lines.join("\n")
}

/// `dsa android restart`: restarts Android now into the downloaded image that waits for it.
///
/// With `--wait` it restarts Android whether or not an image waits, as the settings apps'
/// Restart button does: into the waiting image if there is one, and otherwise by stopping it
/// and starting it again (a start boots the newest image anyway). It returns once Android runs
/// again, and its JSON is the status, as `dsa start --wait --json` prints, with `restarting`
/// and `detail` added. A stopped Android is started.
fn android_restart(
    invocation: &Invocation,
    client: &mut HostApiClient,
    connector: &mut dyn Connector,
) -> Result<String, String> {
    // Opened before the restart is asked for, so the watch sees it go down, however fast.
    let mut watch = if invocation.wait {
        Some(status_watch(&mut *connector).map_err(|e| e.to_string())?)
    } else {
        None
    };
    let (version, detail) = client.restart_for_update().map_err(|e| e.to_string())?;
    let Some(watch) = watch.as_mut() else {
        return Ok(if invocation.json {
            json!({ "restarting": version, "detail": detail }).to_string()
        } else {
            detail
        });
    };
    let deadline = Instant::now() + invocation.timeout;
    // The next status the watch tells, or what the command says when its time is up.
    let mut next = |status: &Status, goal: &str| {
        watch.next_status(deadline).map_err(|error| match error {
            ClientError::Transport(TransportError::Timeout) => format!(
                "Android has not {goal} after {} seconds: {}",
                invocation.timeout.as_secs(),
                describe(status)
            ),
            other => other.to_string(),
        })
    };
    let running = [SessionState::Active, SessionState::Dozing];
    let mut status = client.status().map_err(|e| e.to_string())?;
    let detail = if version.is_some() {
        // The service restarts it within a moment: wait for it to go down and come back.
        let mut went_down = false;
        loop {
            went_down |= !running.contains(&status.state);
            if went_down && running.contains(&status.state) {
                break;
            }
            status = next(&status, "restarted")?;
        }
        detail
    } else {
        if status.state != SessionState::Stopped {
            status = client.stop().map_err(|e| e.to_string())?;
            while status.state != SessionState::Stopped {
                status = next(&status, "stopped")?;
            }
        }
        status = client.start().map_err(|e| e.to_string())?;
        loop {
            if running.contains(&status.state) {
                break;
            }
            // The service answers a start once the session has moved on, so a Stopped
            // answer means the start has already failed. A Stalled Android keeps booting.
            if status.state == SessionState::Stopped {
                return Err(format!("Android did not start: {}", describe(&status)));
            }
            status = next(&status, "started")?;
        }
        "Android restarted. Its app windows closed; open the apps again".to_string()
    };
    Ok(if invocation.json {
        let mut value = status_json(&status);
        value["restarting"] = version.into();
        value["detail"] = detail.into();
        value.to_string()
    } else {
        format!("{detail}\n{}", describe(&status))
    })
}

/// `dsa android install-image <folder>`: installs the Android image in the folder (a signed
/// `hosted-images.json` and the files it names, as a development build leaves them) into the image
/// store the service boots from. The service program beside this one does it, reading the
/// installed configuration: the list's signature is checked against the keys the service
/// trusts, and the image goes through the update rules and hash checks. The image store is
/// the machine's, so it needs an administrator.
fn android_install_image(invocation: &Invocation) -> Result<String, String> {
    let folder = invocation
        .file
        .as_deref()
        .ok_or("dsa android install-image needs the folder that holds the image")?;
    let folder = std::path::absolute(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    if let Some(why) = dsa_host_core::update::local::folder_problem(&folder) {
        return Err(why);
    }
    #[cfg(windows)]
    {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let service = exe.with_file_name("dsa-hostd.exe");
        if !service.is_file() {
            return Err(format!(
                "{} is missing; dsa android install-image runs the service program installed \
                 beside dsa",
                service.display()
            ));
        }
        let status = std::process::Command::new(&service)
            .arg("install-image")
            .arg(&folder)
            .status()
            .map_err(|e| format!("running {}: {e}", service.display()))?;
        if status.success() {
            Ok(String::new())
        } else {
            Err(format!(
                "the image in {} was not installed (the reason is above); run dsa from a \
                 prompt started as administrator, as the image is shared by every user",
                folder.display()
            ))
        }
    }
    #[cfg(not(windows))]
    {
        Err(format!(
            "the image in {} was not installed: dsa android install-image installs the image \
             of a Windows development build, and this host's service has no such command",
            folder.display()
        ))
    }
}

/// `dsa virtualization plan <cause>... [--lang <tag>]`: what [Fix and restart] changes for
/// the causes named (as `virtualization_fixes` in `dsa status --json` names them), and every text
/// it shows, in the language `--lang` names (English without it). Causes software cannot change
/// and names this build does not know are left out. It changes nothing and asks no service.
fn virtualization_plan(invocation: &Invocation) -> String {
    use dsa_host_core::host_virtualization::VirtualizationCause;
    use dsa_host_core::ui_language::UiLanguage;
    let lang = invocation
        .lang
        .as_deref()
        .map(UiLanguage::from_tag_or_english)
        .unwrap_or_default();
    let causes: Vec<VirtualizationCause> = invocation
        .virtualization
        .iter()
        .flat_map(|word| word.split(','))
        .filter_map(|name| VirtualizationCause::from_name(name.trim()))
        .collect();
    let plan = dsa_host_core::virtualization_fix::plan(lang, &causes);
    if invocation.json {
        return virtualization_plan_json(&plan).to_string();
    }
    match &plan.arguments {
        None => {
            "Nothing here can be changed by software: follow the steps dsa status gives".to_string()
        }
        Some(arguments) => format!(
            "{}\nTo change it, run as an administrator: dsa {}",
            plan.confirm_text,
            arguments.join(" ")
        ),
    }
}

/// [`virtualization_plan`] as JSON: `causes`, `arguments` (the helper's, null when nothing can
/// be changed), `button`, `confirm` (`title`, `text`, `action`), `restart` (`title`,
/// `question`, `now`, `later`), `outcomes` (each with `name`, `exit_code`, `text` and
/// `ask_restart`) and `declined`.
pub fn virtualization_plan_json(plan: &dsa_host_core::virtualization_fix::FixPlan) -> Value {
    json!({
        "causes": plan.causes.iter().map(|cause| cause.as_str()).collect::<Vec<_>>(),
        "arguments": plan.arguments,
        "button": plan.button,
        "confirm": {
            "title": plan.confirm_title,
            "text": plan.confirm_text,
            "action": plan.confirm_action,
        },
        "restart": {
            "title": plan.restart_title,
            "question": plan.restart_question,
            "now": plan.restart_now,
            "later": plan.restart_later,
        },
        "outcomes": plan.outcomes.iter().map(|(outcome, text)| json!({
            "name": outcome.as_str(),
            "exit_code": outcome.exit_code(),
            "text": text,
            "ask_restart": outcome.asks_restart(),
        })).collect::<Vec<_>>(),
        "declined": plan.declined,
    })
}

/// `dsa virtualization fix <cause>...|all [--from-setup]`: turns on the causes named that read
/// as off now, and only those, as an administrator (a settings app runs it through the
/// operating system's administrator prompt after the user approved what changes; setup runs it
/// as the system). Returns what it says and its exit code
/// ([`dsa_host_core::virtualization_fix::FixOutcome::exit_code`]).
pub fn virtualization_fix(invocation: &Invocation) -> (String, u8) {
    use dsa_host_core::virtualization_fix::{log_line, parse_requested, FixOutcome};
    let words: Vec<&str> = invocation
        .virtualization
        .iter()
        .map(String::as_str)
        .collect();
    let asked = match parse_requested(&words) {
        Ok(asked) => asked,
        Err(why) => {
            let outcome = FixOutcome::Failed;
            return (
                format!("{why}; {}", log_line(&[], outcome)),
                outcome.exit_code(),
            );
        }
    };
    #[cfg(windows)]
    {
        let (outcome, lines) =
            dsa_host_windows::virtualization_fix::run(&asked, invocation.from_setup);
        (lines.join("\n"), outcome.exit_code())
    }
    #[cfg(not(windows))]
    {
        let _ = asked;
        let outcome = FixOutcome::Unsupported;
        (
            format!(
                "this host's system has nothing software can change for this; {}",
                log_line(&[], outcome)
            ),
            outcome.exit_code(),
        )
    }
}

/// `dsa android version` and `dsa android use`.
fn android_version(invocation: &Invocation, client: &mut HostApiClient) -> Result<String, String> {
    let report = match (invocation.command, invocation.android) {
        (Command::AndroidUse, Some(channel)) => {
            match client.use_android_version(channel, invocation.erase_data) {
                Err(why) if why.data_would_be_lost() => {
                    return Err(format!(
                        "{OLDER_ANDROID_WARNING}\nRun dsa android use {} --erase-data to move.",
                        channel.to_wire()
                    ))
                }
                other => other.map_err(|e| e.to_string())?,
            }
        }
        _ => client.android_versions().map_err(|e| e.to_string())?,
    };
    Ok(if invocation.json {
        android_versions_json(&report).to_string()
    } else {
        android_versions_text(&report)
    })
}

/// Where DSA's own updates come from on Linux, where it has no updater of its own.
const LINUX_PROGRAM_UPDATES: &str =
    "Program updates: from the system's package manager (software center, apt, dnf or zypper)";

/// The release channel line of `dsa settings`: which releases DSA takes, and on Linux what
/// the channel changes.
fn describe_channel(prereleases: bool, available: bool) -> String {
    let channel = if prereleases {
        "pre-release (pre-releases and stable releases; prerelease-updates on)"
    } else {
        "stable (stable releases only; prerelease-updates off)"
    };
    if !available {
        format!("Update channel: {channel} (this installation does not update DSA)")
    } else if cfg!(target_os = "linux") {
        format!("Update channel: {channel}; DSA's package repository entries follow it")
    } else {
        format!("Update channel: {channel}")
    }
}

/// What the user's graphics renderer runs on, as their window manager last said, in words.
pub fn describe_graphics(state: &GraphicsState) -> String {
    let with = |what: &str| {
        if state.detail().is_empty() {
            what.to_string()
        } else {
            format!("{what}: {}", state.detail())
        }
    };
    match state {
        GraphicsState::Unknown => "the window manager has not said what it renders on".into(),
        GraphicsState::Native(_) => with("renders on a native Vulkan driver"),
        GraphicsState::Layered(_) => with("renders through Dozen (Vulkan on Direct3D 12)"),
        GraphicsState::LayeredOnCpu(_) => {
            with("renders through Dozen on the CPU (no GPU has Direct3D 12), so games are slow")
        }
        GraphicsState::Unavailable(_) => with("no Vulkan to render on, so Android does not start"),
    }
}

/// The settings, one per line.
pub fn describe_settings(report: &SettingsReport) -> String {
    let settings = &report.settings;
    let facts = &report.facts;
    let available = |value: bool, available: bool| {
        if available {
            on_off(value).to_string()
        } else {
            format!("{} (this installation does not update it)", on_off(value))
        }
    };
    let mut lines = vec![
        format!("Render GPU: {}", settings.render_gpu),
        format!(
            "Vulkan driver: {} ({})",
            settings.vulkan_driver,
            describe_graphics(&report.graphics)
        ),
        format!("Freeze when idle: {}", on_off(settings.freeze)),
        format!(
            "Web links open in: {}",
            if settings.android().links_in_android {
                "Android apps"
            } else {
                "the default browser"
            }
        ),
        format!("Clipboard sharing: {}", on_off(settings.clipboard)),
        if cfg!(target_os = "linux") {
            // The .deb and the .rpm add DSA's package repository, so DSA comes with the
            // system's other updates and the program has no updater of its own there.
            LINUX_PROGRAM_UPDATES.to_string()
        } else {
            format!(
                "Program updates: {}",
                available(settings.program_updates, facts.program_updates_available)
            )
        },
        describe_channel(settings.prerelease_updates, facts.update_channel_available),
        format!(
            "Image updates: {}",
            available(settings.image_updates, facts.image_updates_available)
        ),
        format!("Input trace: {}", on_off(settings.input_trace)),
        format!("Resize trace: {}", on_off(settings.resize_trace)),
        format!(
            "Root elevation: {} (the computer's; it applies from the next start of Android)",
            on_off(settings.android().root_elevation)
        ),
        format!(
            "adb shell root: {}",
            describe_root_level(&report.adb_shell_root)
        ),
        format!(
            "Root approval: {}",
            match report.root_approval.as_str() {
                "owner" => "owner (each request asks only that you confirm it is you)",
                "admin" => {
                    "admin (each request asks the computer's administrator approval, and that you \
                     confirm it is you when another account gave it)"
                }
                _ => "not reported",
            }
        ),
        format!(
            "Install policy: {} ({})",
            report.install.policy.mode,
            match report.install.policy.mode {
                dsa_host_core::install_policy::Mode::Open => "every install goes through",
                dsa_host_core::install_policy::Mode::NoSideload => {
                    "installs from a store app, and APKs signed by a certificate on the allowlist"
                }
                dsa_host_core::install_policy::Mode::Allowlist => {
                    "only APKs signed by a certificate on the allowlist"
                }
            }
        ),
        if report.install.policy.allowlist.is_empty() {
            "Install allowlist: empty".to_string()
        } else {
            format!(
                "Install allowlist: {}",
                report.install.policy.allowlist_text().join("; ")
            )
        },
        format!(
            "Memory limit: {}",
            match settings.memory_limit_mb {
                0 => "none".to_string(),
                mb => format!("{mb} MiB at most"),
            }
        ),
        if settings.android().developer_mode {
            format!("Developer mode: on (adb connect {})", adb_address(settings))
        } else {
            format!(
                "Developer mode: off (adb port {})",
                settings.android().adb_port
            )
        },
        format!(
            "adb auto-connect: {} ({})",
            on_off(settings.android().adb_auto_connect),
            describe_auto_connect(report.adb_auto_connect_state)
        ),
        format!(
            "ARM translation: {} (dsa arm-translation status says whether a package is installed)",
            on_off(settings.android().arm_translation)
        ),
        format!(
            "Text messages with this computer's SIM: {} (cellular)",
            on_off(settings.android().cellular)
        ),
        format!(
            "Stop background apps without asking: {}",
            on_off(settings.stop_without_asking)
        ),
        format!(
            "File sharing: {}{}",
            on_off(settings.file_sharing),
            if settings.shared_folders.is_empty() {
                " (no folder chosen)".to_string()
            } else {
                format!(" ({})", settings.shared_folders.join(", "))
            } + &describe_folder_states(&report.folder_states)
        ),
        format!(
            "Trust the root certificates added to this computer: {} ({} found)",
            on_off(settings.host_certificates),
            report.imported_certificates.len()
        ),
        format!(
            "Restart into a downloaded Android image by itself: {} (image-auto-restart)",
            on_off(settings.image_auto_restart)
        ),
        format!(
            "Start Android when you sign in: {} (start-at-sign-in)",
            on_off(settings.start_at_sign_in)
        ),
        format!(
            "An app's full screen: {} (app-fullscreen); bars hidden alone: {} (app-immersive)",
            describe_full_screen_place(settings.app_full_screen.fullscreen),
            describe_full_screen_place(settings.app_full_screen.immersive)
        ),
        format!(
            "A full screen title bar at the top edge of the screen: {} (app-top-edge-reveal)",
            on_off(settings.app_full_screen.top_edge_reveal)
        ),
    ];
    // Under the root approval line: this computer's polkit keeps no record of the approving
    // administrator, and how to turn the record on.
    if report.root_approver_unrecorded {
        let notice = format!(
            "  {}",
            dsa_host_core::root_approval::ui_text::approver_unrecorded_notice(
                dsa_host_core::ui_language::UiLanguage::English
            )
        );
        match lines
            .iter()
            .position(|line| line.starts_with("Root approval:"))
        {
            Some(at) => lines.insert(at + 1, notice),
            None => lines.push(notice),
        }
    }
    // Only Windows 11 has such gestures. Hidden where the window manager found none, as the
    // settings app hides it.
    let has_gestures = match report.touch_gestures {
        TouchGesturesState::Unsupported => false,
        TouchGesturesState::Unknown => cfg!(windows),
        TouchGesturesState::Available | TouchGesturesState::Failed(_) => true,
    };
    if has_gestures {
        lines.push(format!(
            "Touch gestures off in DSA app windows: {} ({})",
            on_off(settings.touch_gestures_off),
            describe_touch_gestures(&report.touch_gestures)
        ));
    }
    for certificate in &report.imported_certificates {
        lines.push(format!(
            "  Root certificate: {} (issued by {}; from {})",
            certificate.subject,
            certificate.issuer,
            describe_certificate_source(&certificate.source, &certificate.location)
        ));
    }
    if !report.install.alternative_stores_allowed {
        lines.push(
            "Alternative stores and microG: not allowed (managed by your organization)".into(),
        );
    }
    if !report.install.google_play_allowed {
        lines.push("Google Play: not allowed (managed by your organization)".into());
    }
    // What the organization's policy decides is marked where it is shown, so a person sees
    // why it does not change.
    let managed_lines = [
        ("install-policy", "Install policy:"),
        ("install-allowlist", "Install allowlist:"),
        ("root-elevation", "Root elevation:"),
        ("root-approval", "Root approval:"),
        ("developer-mode", "Developer mode:"),
    ];
    for (name, start) in managed_lines {
        if report.install.is_managed(name) {
            if let Some(line) = lines.iter_mut().find(|line| line.starts_with(start)) {
                line.push_str(" [managed by your organization]");
            }
        }
    }
    lines.push(format!("Service version: {}", facts.version));
    if let Some(version) = &facts.guest_version {
        lines.push(format!("Android image: {version}"));
    }
    if let Some(dir) = &facts.log_dir {
        lines.push(format!("Service log folder: {dir}"));
    }
    lines.join("\n")
}

/// The memory report as one JSON object. Sizes in KiB; `guest` is null until Android has
/// reported, and `age_seconds` says how old its report is.
///
/// `apps`, `google_play` and each process's `resident_kb` and `compressed_kb` are what the
/// processes cost: resident pages, plus what zram holds of theirs at its measured compression,
/// never the swapped-out size their PSS counts. `compressed_kb` is null when zram's
/// compression could not be measured. `google_play` is null while none of its processes runs.
///
/// `page_reporting` is null when Android's kernel does not say what it reported. Otherwise it
/// has the free memory the host has back now and the free memory it does not, the memory
/// reported since boot, how fast it went back since the report before (`reported_kb_per_minute`,
/// null for the first report), and the reported free memory the host took back in with a
/// neighbour and the guest reported again.
///
/// `breakdown` is what the memory page shows: `total_kb` is `private_kb` (what each process has
/// alone, Task Manager's "Memory" column) and `shared_kb` (what processes share, each page once,
/// null when it could not be counted) together. Of `shared_kb`, `files_kb` is the pages of
/// Android's files that its processes hold, and `free_kb` what the kernel holds and does not use. `parts` has them by app, service, use and program, and adds up to the total. Each row has
/// the word its description goes by (`about`), its `title` and `text` in English, and for an app
/// its `package_name` and whether it is in `front`, in the `background` or `cached`.
///
/// `host` has each process by itself. Its `working_set_kb` counts what it shares too, so their
/// sum is no total. `ballooned_kb` is memory added while Android ran that the host has taken back.
///
/// `not_in_ram_kb` is in no total: what the processes have of their own and do not hold. `moved_kb` of it
/// the host packed or wrote to its disk, `unheld_kb` is in RAM and no process holds it, and the rest was
/// never touched; both are null when the host does not say. So the three measures are `total_kb` for what
/// is in RAM, `with_moved_kb` for that and what the host moved, and `private_committed_kb` for what is
/// committed to the processes alone.
pub fn memory_json(memory: &MemorySnapshot) -> Value {
    dsa_host_core::memory::snapshot_json(memory)
}

/// This machine's GPUs, and which one drives the primary monitor.
pub fn gpus_json() -> Value {
    #[cfg(windows)]
    {
        use dsa_host_windows::compositor::display_gpu::{adapter_names, display_sources};
        let adapters = adapter_names();
        let primary = display_sources().ok().and_then(|sources| {
            sources
                .into_iter()
                .find(|source| source.x == 0 && source.y == 0)
                .map(|source| source.adapter)
        });
        json!({
            "gpus": adapters.iter().map(|adapter| json!({
                "name": adapter.name,
                "luid": adapter.luid.to_string(),
                "primary_display": Some(adapter.luid) == primary,
            })).collect::<Vec<_>>(),
        })
    }
    #[cfg(not(windows))]
    {
        json!({ "gpus": [] })
    }
}

/// The render GPU `dsa settings set render-gpu <value>` asks the service for: a keyword, or
/// part of the name of a GPU `gpus` (what `dsa gpus --json` prints) lists. Anything else is
/// refused before it reaches the service, with the names to choose from.
pub fn render_gpu_choice(value: &str, gpus: &Value) -> Result<String, String> {
    let names: Vec<String> = gpus["gpus"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|gpu| gpu["name"].as_str())
                .filter(|name| !name.trim().is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    dsa_host_core::settings::check_render_gpu_choice(value, &names)
}

/// The Vulkan devices this computer's Vulkan loader lists, whether each is a native driver or
/// Dozen (Vulkan on Direct3D 12), whether Microsoft's Compatibility Pack (which carries Dozen)
/// is installed, and what each `vulkan_driver` setting would render on. `null` where the
/// platform has no choice of Vulkan implementation.
pub fn vulkan_json() -> Value {
    #[cfg(windows)]
    {
        use dsa_host_windows::render_gpu::GpuRequest;
        use dsa_host_windows::vulkan_driver::{self, VulkanDriverSetting};
        let pack = vulkan_driver::find_compatibility_pack();
        let found = vulkan_driver::look_with(pack.clone());
        let device = |d: &vulkan_driver::VulkanDevice| {
            json!({
                "name": d.name,
                "luid": d.luid.map(|luid| luid.to_string()),
                "kind": if d.is_native() {
                    "native"
                } else if d.is_dozen() {
                    "dozen"
                } else {
                    "other"
                },
                "cpu": d.on_cpu(),
            })
        };
        let choice = |setting: VulkanDriverSetting| {
            let plan = vulkan_driver::plan(setting, &found, &GpuRequest::Ranking);
            json!({
                "outcome": match plan.outcome {
                    vulkan_driver::DriverOutcome::Native => "native",
                    vulkan_driver::DriverOutcome::Dozen => "dozen",
                    vulkan_driver::DriverOutcome::DozenOnCpu => "dozen-cpu",
                    vulkan_driver::DriverOutcome::None => "unavailable",
                },
                "reason": plan.reason,
            })
        };
        json!({
            "devices": found.devices.iter().map(device).collect::<Vec<_>>(),
            "loader_failure": found.failure,
            "compatibility_pack": pack.as_ref().map(|(root, _)| root.display().to_string()),
            "dozen_manifest": found.pack.as_ref().map(|pack| pack.manifest.display().to_string()),
            "elevated": found.elevated,
            "auto": choice(VulkanDriverSetting::Auto),
            "native": choice(VulkanDriverSetting::Native),
            "dozen": choice(VulkanDriverSetting::Dozen),
        })
    }
    #[cfg(not(windows))]
    {
        Value::Null
    }
}

/// [`vulkan_json`] in words.
pub fn describe_vulkan(vulkan: &Value) -> String {
    if vulkan.is_null() {
        return String::new();
    }
    let mut lines = vec!["Vulkan devices:".to_string()];
    let devices = vulkan["devices"].as_array().cloned().unwrap_or_default();
    if devices.is_empty() {
        lines.push(format!(
            "  none{}",
            vulkan["loader_failure"]
                .as_str()
                .map(|why| format!(" ({why})"))
                .unwrap_or_default()
        ));
    }
    for device in &devices {
        let kind = match (device["kind"].as_str(), device["cpu"].as_bool()) {
            (Some("dozen"), Some(true)) => "Dozen on the CPU",
            (Some("dozen"), _) => "Dozen (Vulkan on Direct3D 12)",
            (Some("native"), _) => "native driver",
            _ => "not used by DSA",
        };
        lines.push(format!(
            "  {} ({kind})",
            device["name"].as_str().unwrap_or_default()
        ));
    }
    lines.push(match vulkan["compatibility_pack"].as_str() {
        Some(root) => format!("Compatibility Pack: installed ({root})"),
        None => "Compatibility Pack: not installed".to_string(),
    });
    if vulkan["elevated"].as_bool() == Some(true) {
        // What this command sees is not what the renderer sees when the renderer runs
        // unelevated, as it does when the service starts it.
        lines.push(
            "This command runs elevated (as an administrator): the Vulkan loader ignores \
             VK_DRIVER_FILES, VK_ICD_FILENAMES and VK_ADD_DRIVER_FILES here, so the lines \
             below are what an elevated process would get; run it without administrator rights \
             to see what DSA's renderer gets"
                .to_string(),
        );
    }
    for setting in ["auto", "native", "dozen"] {
        lines.push(format!(
            "vulkan-driver {setting}: {}",
            vulkan[setting]["reason"].as_str().unwrap_or_default()
        ));
    }
    lines.join("\n")
}

fn describe_gpus(gpus: &Value) -> String {
    let list = gpus["gpus"].as_array().cloned().unwrap_or_default();
    if list.is_empty() {
        return "no GPU found".into();
    }
    list.iter()
        .map(|gpu| {
            let mut line = gpu["name"].as_str().unwrap_or_default().to_string();
            if gpu["primary_display"].as_bool() == Some(true) {
                line.push_str(" (drives the primary monitor)");
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// `dsa files winfsp`: whether WinFsp, which shows Android's files at `\\dsx\Android`, is
/// installed, and the package beside DSA that installs it. Other hosts need no such program.
fn winfsp(invocation: &Invocation) -> Result<String, String> {
    #[cfg(windows)]
    let (installed, package) = {
        let found = dsa_host_windows::android_files::winfsp();
        (
            found.installed,
            found.package.map(|p| p.display().to_string()),
        )
    };
    #[cfg(not(windows))]
    let (installed, package): (bool, Option<String>) = (true, None);
    Ok(if invocation.json {
        json!({ "needed": cfg!(windows), "installed": installed, "package": package }).to_string()
    } else if installed {
        "WinFsp is installed".to_string()
    } else {
        match package {
            Some(package) => format!(
                "WinFsp is not installed, so Android's files are not shown; 
                 `dsa files install-winfsp` installs it from {package}"
            ),
            None => "WinFsp is not installed, and its package is not beside DSA; 
                     install DSA again with its setup program"
                .to_string(),
        }
    })
}

/// `dsa files install-winfsp`, run as an administrator.
fn install_winfsp() -> Result<String, String> {
    #[cfg(windows)]
    {
        dsa_host_windows::android_files::install_winfsp()?;
        Ok(r"WinFsp is installed; Android's files are shown at \\dsx\Android".to_string())
    }
    #[cfg(not(windows))]
    {
        Err("this host needs no WinFsp".to_string())
    }
}

/// `dsa files`, and `dsa files open`: the path every program of the user opens Android's whole
/// file tree at, which the service gives once it has started Android.
fn android_files(invocation: &Invocation, client: &mut HostApiClient) -> Result<String, String> {
    let path = client.android_files().map_err(|e| e.to_string())?;
    if invocation.command == Command::FilesOpen {
        // Without WinFsp the path never answers; say so now rather than after the wait below.
        #[cfg(windows)]
        if !dsa_host_windows::android_files::winfsp().installed {
            return Err(winfsp(&Invocation {
                json: false,
                ..invocation.clone()
            })?);
        }
        // Explorer given a path that does not answer opens the user's Documents instead.
        #[cfg(windows)]
        dsa_host_windows::android_files::reachable(&path, std::time::Duration::from_secs(90))?;
        #[cfg(windows)]
        dsa_host_windows::android_files::open_in_explorer(&path)?;
        // The desktop's own file manager.
        #[cfg(not(windows))]
        std::process::Command::new(if cfg!(target_os = "macos") {
            "/usr/bin/open"
        } else {
            "xdg-open"
        })
        .arg(&path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("{path} cannot be opened in a file manager: {e}"))?;
    }
    Ok(if invocation.json {
        json!({ "path": path }).to_string()
    } else if invocation.command == Command::FilesOpen {
        format!("Opened Android's files ({path})")
    } else {
        format!("Android's files: {path}")
    })
}

/// `dsa settings`, and `dsa settings set`.
fn settings(invocation: &Invocation, client: &mut HostApiClient) -> Result<String, String> {
    if let Some(change @ (Change::ShowDevice | Change::Device(..) | Change::ResetDevice(_))) =
        &invocation.change
    {
        return device::run(change, invocation.json, client);
    }
    let turning_on = matches!(invocation.change, Some(Change::RootElevation(true)));
    let setting_mode = matches!(invocation.change, Some(Change::RootApproval(_)));
    if invocation.root_approval.is_some() && !turning_on {
        return Err("--root-approval goes with dsa settings set root-elevation on".to_string());
    }
    if invocation.account.is_some() && !setting_mode && invocation.root_approval.is_none() {
        return Err(
            "--account goes with dsa settings set root-approval, or with --root-approval"
                .to_string(),
        );
    }
    let mut report = client.android_settings().map_err(|e| e.to_string())?;
    // A setting the organization's policy decides is refused here, with why, before asking the
    // service, which refuses it too.
    if let Some(name) = invocation.change.as_ref().and_then(Change::managed_name) {
        if report.install.is_managed(name) {
            return Err(format!(
                "{name} is managed by your organization on this computer, so it cannot be \
                 changed here; ask whoever manages this computer"
            ));
        }
    }
    let install_change = match &invocation.change {
        Some(Change::InstallPolicy(mode)) => Some(dsa_host_core::install_policy::InstallPolicy {
            mode: *mode,
            ..report.install.policy.clone()
        }),
        Some(Change::InstallAllowlist(list)) => {
            Some(dsa_host_core::install_policy::InstallPolicy {
                allowlist: list.clone(),
                ..report.install.policy.clone()
            })
        }
        Some(Change::InstallAllowlistAdd(entry)) => {
            let mut policy = report.install.policy.clone();
            if !policy.allowlist.contains(entry) {
                policy.allowlist.push(entry.clone());
                policy.allowlist.sort();
            }
            Some(policy)
        }
        Some(Change::InstallAllowlistRemove(entry)) => {
            let mut policy = report.install.policy.clone();
            if !policy.allowlist.contains(entry) {
                return Err(format!("{entry} is not on the install allowlist"));
            }
            policy.allowlist.retain(|kept| kept != entry);
            Some(policy)
        }
        _ => None,
    };
    if let Some(policy) = install_change {
        client
            .set_install_policy(&policy)
            .map_err(|e| e.to_string())?;
        report = client.android_settings().map_err(|e| e.to_string())?;
    } else if let Some(Change::LocalhostPort(set)) = &invocation.change {
        client
            .set_guest_port(set.clone())
            .map_err(|e| e.to_string())?;
        report = client.android_settings().map_err(|e| e.to_string())?;
    } else if let Some(change) = &invocation.change {
        let mut wanted = report.settings.clone();
        match change {
            Change::RenderGpu(value) => {
                wanted.render_gpu = render_gpu_choice(value, &gpus_json())?;
            }
            Change::VulkanDriver(value) => wanted.vulkan_driver = value.clone(),
            Change::Freeze(on) => wanted.freeze = *on,
            Change::LinksInAndroid(on) => wanted.set_android(AndroidOptions {
                links_in_android: *on,
                ..wanted.android()
            }),
            Change::Clipboard(on) => wanted.clipboard = *on,
            Change::ProgramUpdates(on) => wanted.program_updates = *on,
            Change::PrereleaseUpdates(on) => wanted.prerelease_updates = *on,
            Change::ImageUpdates(on) => wanted.image_updates = *on,
            Change::InputTrace(on) => wanted.input_trace = *on,
            Change::ResizeTrace(on) => wanted.resize_trace = *on,
            Change::MemoryLimit(mb) => wanted.memory_limit_mb = *mb,
            Change::DeveloperMode(on) => wanted.set_android(AndroidOptions {
                developer_mode: *on,
                ..wanted.android()
            }),
            Change::AdbPort(port) => wanted.set_android(AndroidOptions {
                adb_port: *port,
                ..wanted.android()
            }),
            Change::AdbAutoConnect(on) => wanted.set_android(AndroidOptions {
                adb_auto_connect: *on,
                ..wanted.android()
            }),
            Change::ArmTranslation(on) => wanted.set_android(AndroidOptions {
                arm_translation: *on,
                ..wanted.android()
            }),
            Change::Cellular(on) => wanted.set_android(AndroidOptions {
                cellular: *on,
                ..wanted.android()
            }),
            Change::ShowDevice | Change::Device(..) | Change::ResetDevice(_) => {
                unreachable!("answered above")
            }
            Change::StopWithoutAsking(on) => wanted.stop_without_asking = *on,
            Change::FileSharing(on) => wanted.file_sharing = *on,
            Change::SharedFolders(folders) => wanted.shared_folders = folders.clone(),
            Change::TouchGesturesOff(on) => wanted.touch_gestures_off = *on,
            Change::AppFullScreen(place) => wanted.app_full_screen.fullscreen = *place,
            Change::AppImmersive(place) => wanted.app_full_screen.immersive = *place,
            Change::AppTopEdgeReveal(on) => wanted.app_full_screen.top_edge_reveal = *on,
            Change::ImageAutoRestart(on) => wanted.image_auto_restart = *on,
            Change::StartAtSignIn(on) => wanted.start_at_sign_in = *on,
            Change::HostCertificates(on) => wanted.host_certificates = *on,
            Change::RootElevation(on) => wanted.set_android(AndroidOptions {
                root_elevation: *on,
                ..wanted.android()
            }),
            Change::RootApproval(_) => {}
            Change::LocalhostPort(_)
            | Change::InstallPolicy(_)
            | Change::InstallAllowlist(_)
            | Change::InstallAllowlistAdd(_)
            | Change::InstallAllowlistRemove(_) => unreachable!("answered above"),
        }
        let account = invocation.account.as_deref().unwrap_or_default();
        if let Change::RootApproval(mode) = change {
            client
                .set_root_approval(mode, account)
                .map_err(|e| e.to_string())?;
            report = client.android_settings().map_err(|e| e.to_string())?;
        } else {
            report = client
                .set_android_settings(&wanted)
                .map_err(|e| e.to_string())?;
            // Set in the same run, so the one administrator approval that turning the
            // feature on takes also gives the mode.
            if let Some(mode) = &invocation.root_approval {
                client
                    .set_root_approval(mode, account)
                    .map_err(|e| e.to_string())?;
                report = client.android_settings().map_err(|e| e.to_string())?;
            }
        }
    }
    if !invocation.json {
        return Ok(describe_settings(&report));
    }
    let mut json = settings_json(&report);
    if invocation.change.is_none() {
        // The settings app reads its settings as it opens, so this tells it whether to go through
        // the first setup without a command of its own each time.
        json["first_setup_due"] = client.first_setup_due().unwrap_or(false).into();
    }
    Ok(json.to_string())
}

/// One task of `list`, as [`tasks_json`] has it.
fn task_json(list: &TaskList, task: &dsa_host_core::tasks::Task) -> Value {
    json!({
        "task_id": task.task_id,
        "package": task.package_name,
        "label": task.label,
        "width": task.bounds.width(),
        "height": task.bounds.height(),
        "display": list.frames.iter().find(|(id, _)| *id == task.task_id).map(|(_, display)| display),
        "focused": task.focused,
    })
}

/// The tasks of `list`, as `dsa tasks --json` prints them.
pub fn tasks_json(list: &TaskList) -> Value {
    json!({
        "tasks": list.tasks.iter().map(|task| task_json(list, task)).collect::<Vec<_>>(),
    })
}

/// One line for each task of `list`, or a line saying there are none.
pub fn describe_tasks(list: &TaskList) -> String {
    if list.tasks.is_empty() {
        return "Android has no app tasks".into();
    }
    let lines: Vec<String> = list
        .tasks
        .iter()
        .map(|task| {
            let mut line = format!(
                "Task {}: {} ({}), {}x{}",
                task.task_id,
                if task.label.is_empty() {
                    &task.package_name
                } else {
                    &task.label
                },
                task.package_name,
                task.bounds.width(),
                task.bounds.height()
            );
            if let Some((_, display_id)) = list.frames.iter().find(|(id, _)| *id == task.task_id) {
                let _ = write!(line, ", display {display_id}");
            }
            if task.focused {
                line.push_str(", focused");
            }
            line
        })
        .collect();
    lines.join("\n")
}

/// What a start failure's first line means for the user, when it holds an error code or says
/// that the computer cannot run Android. Other reasons are already plain and stay as they are. The codes
/// arrive as text, so this names no host API. Virtualization being off is read by core
/// ([`dsa_host_core::start_failure::virtualization_off`]), as every other surface reads it, and
/// names only the causes the host found when the line carries its reading.
fn plain_start_failure(first_line: &str) -> Option<String> {
    use dsa_host_core::start_failure::{virtualization_off, virtualization_text};
    if virtualization_off(first_line) {
        return Some(virtualization_text(
            dsa_host_core::ui_language::UiLanguage::English,
            first_line,
        ));
    }
    plain_error_code(first_line).map(str::to_string)
}

/// [`plain_start_failure`] for the error codes other than virtualization's.
fn plain_error_code(first_line: &str) -> Option<&'static str> {
    const CONFIGURATION: &str = "the host refused the settings for Android's virtual machine; \
        update or reinstall DSA";
    const MEMORY: &str = "there is not enough memory to start Android; \
        close other apps and try again";
    const DISK: &str = "a disk problem kept Android from starting; \
        free up space or check the drive, then try again";
    const GENERAL: &str = "Android could not start; \
        try again, and check the details if it keeps failing";
    let codes: Vec<String> = first_line
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|token| {
            token.len() == 10
                && token.starts_with("0x")
                && token[2..].chars().all(|c| c.is_ascii_hexdigit())
        })
        .map(str::to_ascii_lowercase)
        .collect();
    let known = codes.iter().find_map(|code| match code.as_str() {
        "0x80070057" | "0x8037010d" => Some(CONFIGURATION),
        "0x8007000e" | "0x80070008" | "0x800705aa" | "0x800705af" => Some(MEMORY),
        "0x80070070" | "0x80070027" | "0x80070017" | "0x8007045d" => Some(DISK),
        _ => None,
    });
    known.or_else(|| (!codes.is_empty()).then_some(GENERAL))
}

/// A line describing `status`, and one more for each piece of news about an update.
///
/// A reason's first line goes in the status line. Any further lines (the end of the guest's
/// console, after a failed start) follow it as they are, so they can be copied whole. A failure
/// that carries an error code reads as a plain sentence, with the raw first line on a
/// `details:` line below it, because that line can hold a whole HCS document.
pub fn describe(status: &Status) -> String {
    let mut line = format!("Android: {}", status.state);
    if let Some(reason) = &status.last_reason {
        let mut lines = reason.lines();
        let first = lines.next().unwrap_or_default();
        // Virtualization being off says on its own that the computer cannot run Android, and
        // what to turn on.
        let host = if dsa_host_core::start_failure::virtualization_off(first) {
            plain_start_failure(first)
        } else {
            dsa_host_core::start_failure::host_problem_reason(first).map(|why| {
                dsa_host_core::start_failure::host_problem_text(
                    dsa_host_core::ui_language::UiLanguage::English,
                    plain_start_failure(why).as_deref().unwrap_or(why),
                )
            })
        };
        // A crash reads as the sentence the user's notice says, with the account below it.
        let crash = dsa_host_core::guest_crash::localized_crash(
            dsa_host_core::ui_language::UiLanguage::English,
            first,
        );
        let sentence = host.or(crash).or_else(|| plain_start_failure(first));
        match sentence.as_deref() {
            Some(sentence) => {
                let _ = write!(line, " (last stopped: {sentence})\ndetails: {first}");
            }
            None => {
                let _ = write!(line, " (last stopped: {first})");
            }
        }
        for detail in lines {
            let _ = write!(line, "\n{detail}");
        }
    }
    for problem in status.problem.iter().flat_map(|problem| problem.lines()) {
        let _ = write!(line, "\nProblem: {problem}");
    }
    for notice in status
        .update_notice
        .iter()
        .flat_map(|notice| notice.lines())
    {
        let _ = write!(line, "\nUpdate: {notice}");
    }
    // An update under way says what it is doing; one that has ended is already in the news.
    if let Some(progress) = status
        .program_update
        .as_ref()
        .filter(|progress| progress.phase.in_progress())
    {
        let _ = write!(line, "\nUpdating DSA: {progress}");
    }
    line
}

fn build() -> String {
    let version = version();
    format!("dsa {version}")
}

/// A watch of the status of the caller's Android, on a connection of its own through
/// `connector`: what each `--wait` waits on. It says the state at once and again at each
/// change, so a command hears of each change as it happens and asks nothing on a timer.
fn status_watch(connector: &mut dyn Connector) -> Result<StatusStream, ClientError> {
    HostApiClient::connect(connector, &build(), Duration::from_secs(10))?.watch_status()
}

/// How long a service that was just started may take to listen on its local API.
const SERVICE_READY: Duration = Duration::from_secs(10);

/// Opens a connection to the service, for a command that needs more than one.
type Connect<'a> = dyn FnMut() -> Result<HostApiClient, String> + 'a;

fn connect(
    connector: &mut dyn Connector,
    starter: Option<&dyn ServiceStarter>,
    can_start: bool,
    timeout: Duration,
) -> Result<HostApiClient, String> {
    match HostApiClient::connect(connector, &build(), timeout) {
        Ok(client) => Ok(client),
        Err(ClientError::Connect(why)) if can_start && starter.is_some() => {
            let starter = starter.unwrap();
            // Armed before the start, so a start that comes at once is not missed.
            let mut starts = service_starts(None);
            starts.arm();
            match starter.start_service() {
                Ok(()) => {
                    // Tried at once, then again only when the service says it listens; the
                    // time limit bounds that wait.
                    let deadline = Instant::now() + SERVICE_READY;
                    let mut failed = None;
                    let reached =
                        dsa_host_core::follower::reach_until(&mut *starts, deadline, || {
                            match HostApiClient::connect(
                                &mut *connector,
                                &build(),
                                Duration::from_secs(1),
                            ) {
                                Ok(client) => Some(Ok(client)),
                                Err(ClientError::Connect(_)) => None,
                                Err(other) => {
                                    failed = Some(other.to_string());
                                    Some(Err(()))
                                }
                            }
                        });
                    match reached {
                        Some(Ok(client)) => return Ok(client),
                        Some(Err(())) => return Err(failed.unwrap_or_default()),
                        None => {}
                    }
                    Err(format!(
                        "cannot reach the DSA service ({why}): the service started, but its transport did not become ready"
                    ))
                }
                Err(start_err) => Err(format!(
                    "cannot reach the DSA service ({why}): starting the service failed: {start_err}"
                )),
            }
        }
        Err(ClientError::Connect(error)) => Err(format!(
            "cannot reach the DSA service ({error}); check that it is installed and running"
        )),
        Err(other) => Err(other.to_string()),
    }
}

/// `dsa update`: asks the service to install the newest version now and, with `--wait`,
/// waits for the service to go away and come back.
fn update(
    invocation: &Invocation,
    mut client: HostApiClient,
    connector: &mut dyn Connector,
) -> Result<String, String> {
    let update = client
        .update_program(UPDATE_ANSWER_TIMEOUT)
        .map_err(|e| e.to_string())?;
    drop(client);
    let answer = |status: Option<&Status>| {
        if invocation.json {
            json!({
                "installing": update.installing,
                "detail": update.detail,
                "status": status.map(status_json),
            })
            .to_string()
        } else {
            match status {
                Some(status) => format!("{}\n{}", update.detail, describe(status)),
                None => update.detail.clone(),
            }
        }
    };
    if !invocation.wait || update.installing.is_none() {
        return Ok(answer(None));
    }
    let deadline = Instant::now() + invocation.timeout;
    let late = |last: Option<Status>| {
        // A setup that failed before it stopped the service leaves it running, and the
        // service says so in its status.
        let now = last
            .as_ref()
            .map(|status| format!("\n{}", describe(status)))
            .unwrap_or_default();
        format!(
            "{}\nthe service has not restarted after {} seconds{now}",
            update.detail,
            invocation.timeout.as_secs()
        )
    };
    // The service goes away while setup replaces it: its watch of the status ends then. Until
    // it does, the watch tells each status, the setup's progress among them.
    let mut last = None;
    let mut starts = service_starts(invocation.endpoint.as_deref());
    starts.arm();
    if let Ok(mut watch) = status_watch(&mut *connector) {
        loop {
            match watch.next_status(deadline) {
                Ok(status) => last = Some(status),
                Err(ClientError::Transport(TransportError::Timeout)) => return Err(late(last)),
                Err(_) => break,
            }
        }
    }
    // Then it comes back: tried at once, and again each time the service says it listens.
    let back = dsa_host_core::follower::reach_until(&mut *starts, deadline, || {
        connect(&mut *connector, None, false, Duration::from_secs(2))
            .and_then(|mut client| client.status().map_err(|e| e.to_string()))
            .ok()
    });
    match back {
        Some(status) => Ok(answer(Some(&status))),
        None => Err(late(last)),
    }
}

/// How an install ended, as one JSON object.
pub fn install_json(outcome: &InstallOutcome) -> Value {
    json!({
        "installed": outcome.installed(),
        "status": outcome.status.code(),
        "package": outcome.package_name,
        "message": outcome.message,
    })
}

/// The line `dsa install` prints when Android refused the APK. It starts with the reason's
/// stable code, which the settings app reads to say the reason in the user's language.
pub fn describe_refusal(name: &str, outcome: &InstallOutcome) -> String {
    format!(
        "not installed ({}): {name}: {outcome}",
        outcome.status.code()
    )
}

/// The line `dsa install` and `dsa apk-info` print for a file refused before Android sees it:
/// a bundle's reason after its stable code, as for a refusal by Android, and a file that is no
/// APK or bundle with its reason alone.
pub fn describe_file_refusal(path: &std::path::Path, refusal: &Refusal) -> String {
    match refusal {
        Refusal::NotAnApp(why) => why.clone(),
        _ => {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            format!("not installed ({}): {name}: {refusal}", refusal.code())
        }
    }
}

/// What this computer's Android takes from a split-APK bundle: the ABIs the running Android
/// lists, or without it those of this computer, with arm64-v8a after x86_64 while ARM
/// translation is installed and on; the density apps draw at on the main screen; and the
/// display languages of this computer, which Android follows.
fn bundle_device(client: Option<&mut HostApiClient>) -> Device {
    let translation = client.and_then(|client| client.arm_translation().ok());
    Device::of_host(
        translation.as_ref(),
        cfg!(target_arch = "aarch64"),
        host_density(),
        &host_locales(),
    )
}

#[cfg(windows)]
fn host_density() -> u32 {
    dsa_host_windows::monitors::system_density()
}

/// Apps draw at a 100% monitor's density (130) where the screen's is not known here.
#[cfg(not(windows))]
fn host_density() -> u32 {
    dsa_host_core::compositor::window_sizing::DENSITY_AT_BASE_DPI
}

#[cfg(windows)]
fn host_locales() -> Vec<String> {
    dsa_host_windows::compositor::system_settings::read().locales
}

/// The languages of the environment: `LANGUAGE`'s list, then `LC_ALL`, `LC_MESSAGES` and
/// `LANG`.
#[cfg(not(windows))]
fn host_locales() -> Vec<String> {
    let mut locales: Vec<String> = Vec::new();
    if let Ok(list) = std::env::var("LANGUAGE") {
        locales.extend(list.split(':').filter(|l| !l.is_empty()).map(String::from));
    }
    for name in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(value) = std::env::var(name) {
            if !value.is_empty() {
                locales.push(value);
            }
        }
    }
    locales
}

/// `dsa install`: opens the APK, makes sure Android runs (and, on Windows, the window manager
/// that shows the app once it is opened), then streams the APK to the service.
fn install(
    invocation: &Invocation,
    mut client: HostApiClient,
    connector: &mut dyn Connector,
) -> Result<String, String> {
    let path = invocation
        .file
        .as_deref()
        .unwrap_or(std::path::Path::new(""));
    // A file that cannot be installed is refused before Android is started for it.
    let file = InstallFile::open(path, &user_tmp()?)
        .map_err(|refusal| describe_file_refusal(path, &refusal))?;
    let step = |line: &str| {
        if invocation.progress {
            use std::io::Write as _;
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{line}");
            let _ = out.flush();
        }
    };
    #[cfg(windows)]
    if invocation.endpoint.is_none() {
        ensure_window_manager()?;
    }
    if !client.status().is_ok_and(|status| {
        matches!(
            status.state,
            SessionState::Active | SessionState::Dozing | SessionState::Frozen
        )
    }) {
        step("stage starting");
    }
    client
        .ensure_running(invocation.timeout, || status_watch(&mut *connector), |_| {})
        .map_err(|e| format!("Android did not start: {e}"))?;
    // An app whose 64-bit code is for arm64-v8a only needs the running Android to translate
    // ARM code. While it does not, the app is refused with that reason before anything is
    // sent, judged by every APK of a bundle, whichever splits it would send.
    file.check_translation(client.arm_translation().ok().as_ref())
        .map_err(|refusal| describe_file_refusal(path, &refusal))?;
    // An app the computer's install policy refuses is not sent: the guest would refuse it too.
    let mut file = file;
    if let Ok(report) = client.android_settings() {
        if let dsa_host_core::install_policy::Verdict::Refused(why) =
            dsa_host_core::install_policy::check_install_file(
                &mut file,
                &report.install.policy,
                report.install.locks(),
            )
        {
            return Err(format!("{} was not installed: {why}", path.display()));
        }
    }
    let (name, outcome) = match file {
        InstallFile::Apk(mut apk) => {
            drop(client);
            let name = apk.name.clone();
            let size = apk.size;
            let libraries = apk.native_libraries.clone();
            step("stage sending");
            let mut sending = Progress {
                inner: apk.reader(),
                sent: 0,
                size,
                shown: None,
                step: &step,
            };
            let outcome = connect(connector, None, false, Duration::from_secs(10))?
                .install_apk_with_libraries(&name, size, &libraries, &mut sending)
                .map_err(|e| format!("{name} was not installed: {e}"))?;
            (name, outcome)
        }
        InstallFile::Bundle(bundle) => {
            // Android runs now, so what it says of its ABIs decides the splits.
            let device = bundle_device(Some(&mut client));
            drop(client);
            let selection = bundle.select(&device);
            let parts = bundle.parts(&selection);
            let libraries = bundle.libraries(&selection);
            let name = bundle.name.clone();
            step("stage sending");
            let mut content = bundle.content(&selection);
            let mut sending = Progress {
                inner: &mut content,
                sent: 0,
                size: bundle.total_size(&selection),
                shown: None,
                step: &step,
            };
            let outcome = connect(connector, None, false, Duration::from_secs(10))?
                .install_parts(&name, &parts, &libraries, &mut sending)
                .map_err(|e| format!("{name} was not installed: {e}"))?;
            (name, outcome)
        }
    };
    if !outcome.installed() {
        return Err(describe_refusal(&name, &outcome));
    }
    Ok(if invocation.json {
        install_json(&outcome).to_string()
    } else {
        format!(
            "Installed {} from {name}",
            outcome.package_name.as_deref().unwrap_or("the app")
        )
    })
}

/// `dsa arm-translation install`: checks the package before anything starts, starts Android
/// when it is not running, and sends the package's image for the add-on disk.
fn install_arm_translation(
    invocation: &Invocation,
    client: HostApiClient,
    connector: &mut dyn Connector,
) -> Result<String, String> {
    let folder = invocation
        .file
        .as_deref()
        .unwrap_or(std::path::Path::new(""));
    install_package(invocation, client, connector, folder)
}

/// Installs the translation package in `folder`, starting Android when it is not running.
fn install_package(
    invocation: &Invocation,
    mut client: HostApiClient,
    connector: &mut dyn Connector,
    folder: &std::path::Path,
) -> Result<String, String> {
    let opened = arm_translation::open_package(folder)?;
    let sha256 = arm_translation::file_sha256(&opened.image)?;
    #[cfg(windows)]
    if invocation.endpoint.is_none() {
        ensure_window_manager()?;
    }
    client
        .ensure_running(invocation.timeout, || status_watch(&mut *connector), |_| {})
        .map_err(|e| format!("Android did not start: {e}"))?;
    drop(client);
    let mut image = std::fs::File::open(&opened.image)
        .map_err(|e| format!("{} cannot be read: {e}", opened.image.display()))?;
    let status = connect(connector, None, false, Duration::from_secs(10))?
        .install_arm_translation(&opened.package, opened.size, &sha256, &mut image)
        .map_err(|e| format!("the ARM translation package was not installed: {e}"))?;
    let done = format!(
        "Installed {} {}",
        opened.package.name, opened.package.version
    );
    Ok(show_arm_translation(invocation, &status, Some(&done)))
}

/// Whether Google's ARM translator can be fetched here: not on an ARM64 computer, whose
/// Android runs ARM apps without a translator.
pub const GOOGLE_FETCH_AVAILABLE: bool = cfg!(not(target_arch = "aarch64"));

/// What `dsa arm-translation fetch google` says before it downloads, and asks to agree to.
pub fn google_notice(image: &google::SdkImage) -> String {
    format!(
        "DSA downloads Google's ARM translator from Google's SDK repository:\n  {} ({} MiB, \
         {})\nIt is Google's software, offered under the Android SDK License: {}\nDSA takes \
         only the translator's files from it, installs them as a translation package, and \
         deletes the rest. DSA does not ship or pass on Google's translator.\nA package made \
         from another translator, such as Digitalis, works the same way: dsa arm-translation \
         install <folder>.",
        image.url,
        image.size >> 20,
        image.path,
        google::TERMS
    )
}

/// What `dsa drm widevine install` says before it downloads, and asks to agree to.
pub fn widevine_notice(image: &google::SdkImage) -> String {
    format!(
        "DSA downloads Google's emulator system image from Google's SDK repository:\n  {} ({} \
         MiB, {})\nIt is Google's software, offered under the Android SDK License: {}\nDSA takes \
         only the Widevine module from it, unchanged, installs it for Android, and deletes the \
         rest. DSA does not ship or pass on Google's Widevine.",
        image.url,
        image.size >> 20,
        image.path,
        widevine::TERMS
    )
}

/// What every Widevine status says about the security level.
pub const WIDEVINE_HD_NOTICE: &str = "Widevine here is L3: streaming services send it standard \
     definition (SD) at most. For high definition, watch in this computer's own browser or app";

/// `dsa drm widevine install`: finds the image for this computer's Android in Google's list,
/// asks (unless `--yes`), takes Widevine's APEX out of it in a folder of its own and installs
/// it. The folder, with the download, is removed whatever happens. Android need not run.
fn install_widevine(
    invocation: &Invocation,
    mut client: HostApiClient,
    connector: &mut dyn Connector,
) -> Result<String, String> {
    let major = android_major(&mut client);
    let abi = widevine::guest_abi();
    let fetch = dsa_host_core::update::web(version());
    let repository = std::env::var(widevine::REPOSITORY_ENV);
    let repository = repository.unwrap_or_else(|_| widevine::REPOSITORY.to_string());
    let image = widevine::find_image(&fetch, &repository, major, abi)?;
    if !invocation.yes && !agree(&widevine_notice(&image)) {
        return Err(
            "Google's image was not downloaded, and nothing was changed. dsa drm widevine \
             install --yes agrees to Google's terms without asking"
                .into(),
        );
    }
    let id = std::process::id();
    // The process ID between dashes keeps the folder while this run uses it.
    let base = user_tmp()?.join(format!("dsa-widevine-{id}-0"));
    let _ = std::fs::remove_dir_all(&base);
    let apex = base.join("module.apex");
    let quiet = invocation.json;
    let mut shown = None;
    let mut progress = |step: google::Progress| {
        if quiet {
            return;
        }
        match step {
            google::Progress::Downloading { done, total } => {
                let percent = (done * 100).checked_div(total).unwrap_or(100);
                if shown != Some(percent / 5) {
                    shown = Some(percent / 5);
                    eprint!("\rDownloading: {} of {} MiB", done >> 20, total >> 20);
                }
            }
            google::Progress::Extracting => eprintln!("\nTaking out the vendor partition"),
            google::Progress::Building => eprintln!("Taking out the Widevine module"),
        }
    };
    // The download takes minutes; the connection is opened again for the install.
    drop(client);
    let work = base.join("download");
    let taken = widevine::take_apex(&fetch, &image, major, abi, &work, &apex, &mut progress);
    let installed = taken.and_then(|package| {
        let mut file = std::fs::File::open(&apex)
            .map_err(|e| format!("{} cannot be read: {e}", apex.display()))?;
        let status = connect(connector, None, false, Duration::from_secs(10))?
            .install_widevine(&package, &mut file)
            .map_err(|e| format!("Widevine was not installed: {e}"))?;
        let done = format!(
            "Installed Widevine from Google's image {} for Android {} ({})",
            package.version, package.android_major, package.abi
        );
        Ok(show_widevine(invocation, &status, Some(&done)))
    });
    let _ = std::fs::remove_dir_all(&base);
    installed
}

/// Where Widevine stands as one JSON object.
pub fn widevine_json(status: &WidevineStatus) -> Value {
    json!({
        "package": status.package.as_ref().map(|package| json!({
            "apex": package.apex,
            "version": package.version,
            "android_major": package.android_major,
            "abi": package.abi,
            "source": package.source,
            "size": package.size,
            "sha256": package.sha256,
            "license": package.license,
        })),
        "installed": status.package.is_some(),
        "on_disk": status.on_disk,
        "running": status.running,
        "active": status.active,
        "restart_needed": status.restart_needed,
        "security_level": widevine::SECURITY_LEVEL,
        "terms_url": widevine::TERMS,
    })
}

/// Where Widevine stands, one fact per line, after `done` when an action was taken.
pub fn describe_widevine(status: &WidevineStatus, done: Option<&str>) -> String {
    let mut lines: Vec<String> = done.map(str::to_string).into_iter().collect();
    lines.push(match &status.package {
        None => "Widevine: not installed (dsa drm widevine install takes it from Google's \
                 emulator image)"
            .to_string(),
        Some(package) => format!(
            "Widevine: {} from Google's image {} for Android {} ({}), from {}",
            package.apex, package.version, package.android_major, package.abi, package.source
        ),
    });
    if status.package.is_some() && !status.on_disk {
        lines.push(
            "The module is not on this user's add-on disk; install it again (dsa drm widevine \
             install)"
                .to_string(),
        );
    }
    lines.push(if !status.running {
        "Android is not running".to_string()
    } else if status.active {
        "Android: runs with Widevine in this boot".to_string()
    } else {
        "Android: runs without Widevine in this boot".to_string()
    });
    if status.restart_needed {
        lines.push("Restart Android to apply this (dsa stop --wait, then dsa start)".to_string());
    }
    lines.push(format!("{WIDEVINE_HD_NOTICE}."));
    if status.package.is_some() {
        lines.push(format!(
            "Widevine is Google's software under Google's terms ({}); DSA does not distribute it",
            widevine::TERMS
        ));
    }
    lines.join("\n")
}

fn show_widevine(invocation: &Invocation, status: &WidevineStatus, done: Option<&str>) -> String {
    if invocation.json {
        widevine_json(status).to_string()
    } else {
        describe_widevine(status, done)
    }
}

/// Starts Android when it is not running, as `dsa gapps install` needs it.
fn start_for_gapps(
    invocation: &Invocation,
    client: &mut HostApiClient,
    connector: &mut dyn Connector,
) -> Result<(), String> {
    #[cfg(windows)]
    if invocation.endpoint.is_none() {
        ensure_window_manager()?;
    }
    client
        .ensure_running(invocation.timeout, || status_watch(&mut *connector), |_| {})
        .map_err(|e| format!("Android did not start: {e}"))
}

/// Starts Android when it is not running, then has the service download, check and put Google Play
/// or microG (`kind`) on the add-on disk, for as long as `told`, which hears each step, answers
/// that it is wanted.
fn install_gapps_told(
    invocation: &Invocation,
    mut client: HostApiClient,
    connector: &mut dyn Connector,
    kind: gapps::Kind,
    told: &mut dyn FnMut(gapps::Progress) -> bool,
) -> Result<GappsStatus, String> {
    // The organization's policy is checked before Android is started for it. The service checks the
    // rival once Android runs, before it downloads anything, in the order every host keeps.
    let (stores_allowed, google_play_allowed) = policy_allows(&mut client);
    let block = match kind {
        gapps::Kind::GooglePlay if !google_play_allowed => {
            Some(alt_stores::Block::OrganizationGooglePlay)
        }
        gapps::Kind::Microg if !stores_allowed => Some(alt_stores::Block::OrganizationStores),
        _ => None,
    };
    if let Some(block) = block {
        return Err(format!(
            "{} was not installed: {}",
            kind.name(),
            block.reason()
        ));
    }
    start_for_gapps(invocation, &mut client, connector)?;
    drop(client);
    connect(connector, None, false, Duration::from_secs(10))?
        .install_gapps_while(kind, told)
        .map_err(|e| format!("{} was not installed: {e}", kind.name()))
}

/// Prints each step of an install the service makes, with `--progress`.
fn show_gapps_progress(invocation: &Invocation) -> impl FnMut(gapps::Progress) + '_ {
    let mut shown: Option<(gapps::Stage, u64)> = None;
    move |news: gapps::Progress| {
        if !invocation.progress {
            return;
        }
        // One line per step, and one per tenth of the bytes of a step that counts them.
        let tenth = (news.total / 10).max(1);
        let new_step = shown.is_none_or(|(stage, _)| stage != news.stage);
        let new_tenth = shown.is_some_and(|(_, done)| news.done / tenth > done / tenth);
        if !new_step && !new_tenth {
            return;
        }
        shown = Some((news.stage, news.done));
        let name = match news.stage {
            gapps::Stage::Listing => "listing",
            gapps::Stage::Downloading => "downloading",
            gapps::Stage::DownloadingServices => "downloading-services",
            gapps::Stage::Building => "building",
            gapps::Stage::Sending => "sending",
        };
        use std::io::Write as _;
        let mut out = std::io::stdout().lock();
        let _ = if news.total > 0 {
            writeln!(out, "stage {name} {} {}", news.done, news.total)
        } else {
            writeln!(out, "stage {name}")
        };
        let _ = out.flush();
    }
}

/// `dsa gapps install`: [`install_gapps_told`], printing each step with `--progress`.
fn install_gapps(
    invocation: &Invocation,
    client: HostApiClient,
    connector: &mut dyn Connector,
) -> Result<String, String> {
    let mut step = show_gapps_progress(invocation);
    let status = install_gapps_told(
        invocation,
        client,
        connector,
        gapps::Kind::GooglePlay,
        &mut |news| {
            step(news);
            true
        },
    )?
    .of(gapps::Kind::GooglePlay);
    let done = match &status.package {
        Some(package) => {
            let mut done = format!(
                "Installed LiteGapps {} {} for Android {} ({})",
                package.variant, package.version, package.android_version, package.arch
            );
            if let Some(services) = &package.services {
                done.push_str(&format!(
                    ", with Google Play services from its build for Android {}",
                    services.android_version
                ));
            }
            done.push_str("; the downloaded packages were deleted once the image was made");
            done
        }
        None => "Installed Google Play".to_string(),
    };
    Ok(show_gapps(invocation, &status, None, Some(&done)))
}

/// `dsa gapps remove`: never starts Android, since an Android that Google's apps keep from
/// starting is exactly when the user needs to remove them. The service forgets them at once, so
/// the next start goes without them; a running Android loses the image now, any other at its
/// next start.
fn remove_gapps(invocation: &Invocation, mut client: HostApiClient) -> Result<String, String> {
    let status = client
        .remove_gapps()
        .map_err(|e| e.to_string())?
        .of(gapps::Kind::GooglePlay);
    let done = if status.guest.is_some() {
        "Removed Google Play; Android's next start deletes its accounts and data"
    } else {
        "Removed Google Play; Android starts without it from its next start, which deletes its \
         accounts and data"
    };
    Ok(show_gapps(invocation, &status, None, Some(done)))
}

/// Where Google Play stands as one JSON object, with what stands in the way of installing it
/// (`blocked_by`: `organization`, `microg`, or null; [`gapps_blocked`]) and why
/// (`blocked_reason`).
pub fn gapps_json(status: &GappsStatus, blocked: Option<alt_stores::Block>) -> Value {
    json!({
        "blocked_by": blocked.map(alt_stores::Block::code),
        "blocked_reason": blocked.map(alt_stores::Block::reason),
        "package": status.package.as_ref().map(|package| json!({
            "variant": package.variant,
            "version": package.version,
            "android_version": package.android_version,
            "sdk": package.sdk,
            "arch": package.arch,
            "file": package.file,
            "source": package.source,
            "md5": package.md5,
            "image_format": package.image_format,
            "services": package.services.as_ref().map(|services| json!({
                "version": services.version,
                "android_version": services.android_version,
                "sdk": services.sdk,
                "file": services.file,
                "source": services.source,
                "md5": services.md5,
                "services_version": services.services_version,
            })),
        })),
        "installed": status.package.is_some(),
        "reinstall_needed": status.reinstall_needed,
        "services_update_needed": status.services_update_needed,
        "android": status.guest.as_ref().map(|guest| json!({
            "installed": guest.installed,
            "active": guest.active,
            "sdk": guest.sdk,
            "abi": guest.abi,
            "abilist": guest.abilist,
            "device_id": guest.device_id,
        })),
        "restart_needed": status.restart_needed,
        "terms_url": gapps::TERMS_URL,
        "registration_url": gapps::REGISTRATION_URL,
    })
}

/// Where Google Play stands, one fact per line, after `done` when an action was taken.
pub fn describe_gapps(status: &GappsStatus, done: Option<&str>) -> String {
    let mut lines: Vec<String> = done.map(str::to_string).into_iter().collect();
    lines.push(match &status.package {
        None => "Google Play: not installed (dsa gapps install downloads it)".to_string(),
        Some(package) => format!(
            "Google Play: LiteGapps {} {} for Android {} ({}), from {}",
            package.variant, package.version, package.android_version, package.arch, package.source
        ),
    });
    if let Some((package, services)) = status
        .package
        .as_ref()
        .and_then(|package| Some((package, package.services.as_ref()?)))
    {
        let version = if services.services_version.is_empty() {
            String::new()
        } else {
            format!("{} ", services.services_version)
        };
        lines.push(format!(
            "Google Play services: {version}from LiteGapps {} {} for Android {}, from {} (the \
             ones in the build for Android {} do not work there)",
            package.variant,
            services.version,
            services.android_version,
            services.source,
            package.android_version
        ));
    }
    if status.package.is_some() {
        lines.push(
            "DSA keeps no downloaded package: each is deleted once the image is made. Whenever \
             DSA makes the image again (a new image format, a lost image), it downloads the \
             newest packages again"
                .to_string(),
        );
    }
    match &status.guest {
        Some(guest) => {
            lines.push(format!(
                "Android: {}",
                if guest.active {
                    "runs with Google's apps in this boot"
                } else {
                    "runs without Google's apps in this boot"
                }
            ));
            if !guest.device_id.is_empty() {
                lines.push(format!("Android ID for Google: {}", guest.device_id));
            }
        }
        None => lines.push("Android is not running".to_string()),
    }
    if status.reinstall_needed {
        lines.push(
            "Install Google Play again (dsa gapps install), or wait: its image was made by an \
             older DSA or is lost, so Android starts without Google's apps, and DSA could not \
             download the packages again to make it again. DSA tries again later"
                .to_string(),
        );
    } else if status
        .package
        .as_ref()
        .is_some_and(|package| package.outdated())
    {
        lines.push(
            "Its image was made by an older DSA, so Android starts without Google's apps until \
             DSA downloads the packages again and makes the image again, at Android's next start"
                .to_string(),
        );
    }
    if status.services_update_needed {
        lines.push(
            "Google Play services in this package do not work on this Android, so Google sign-in \
             fails. At Android's next start DSA downloads the packages for this Android and the \
             next Android version again (the latter about 150 MB) and makes the image again with \
             Google Play services from the latter; dsa gapps install does it now. Until then the \
             image stays in use, and when DSA cannot download, it tries again later. The \
             packages are deleted once the image is made"
                .to_string(),
        );
    }
    if status.restart_needed {
        lines.push("Restart Android to apply this (dsa stop --wait, then dsa start)".to_string());
    }
    if status.package.is_some() {
        lines.push(format!(
            "Google's apps follow Google's terms ({}); DSA does not distribute them. Google lets \
             an uncertified device sign in once it is registered at {}",
            gapps::TERMS_URL,
            gapps::REGISTRATION_URL
        ));
    }
    lines.join("\n")
}

fn show_gapps(
    invocation: &Invocation,
    status: &GappsStatus,
    blocked: Option<alt_stores::Block>,
    done: Option<&str>,
) -> String {
    if invocation.json {
        gapps_json(status, blocked).to_string()
    } else {
        match blocked {
            Some(blocked) => format!(
                "{}\nGoogle Play cannot be installed now: {}",
                describe_gapps(status, done),
                blocked.reason()
            ),
            None => describe_gapps(status, done),
        }
    }
}

/// What the running Android has of the two packages Google Play and microG both take, with the
/// certificates each is really signed with; nothing while Android is not running, when the
/// packages cannot be asked about.
fn play_packages(client: &mut HostApiClient) -> alt_stores::PlayPackages {
    alt_stores::PlayPackages {
        services: client
            .package_state(alt_stores::PLAY_SERVICES_PACKAGE)
            .ok()
            .flatten(),
        store: client
            .package_state(alt_stores::PLAY_STORE_PACKAGE)
            .ok()
            .flatten(),
    }
}

/// What stands in the way of installing Google Play, in the order every host checks it: the
/// organization's policy (`google_play_allowed`), then microG when the user chose it or the running
/// Android has it (`status`; the packages cannot be asked about otherwise).
fn gapps_blocked(
    client: &mut HostApiClient,
    google_play_allowed: bool,
    status: &GappsStatus,
) -> Option<alt_stores::Block> {
    let play = if google_play_allowed && status.guest.is_some() {
        play_packages(client)
    } else {
        alt_stores::PlayPackages::default()
    };
    let microg_chosen = status.of(gapps::Kind::Microg).package.is_some();
    alt_stores::google_play_install_blocked(google_play_allowed, microg_chosen, &play)
}

/// Whether the organization's policy allows the alternative stores and microG, and Google
/// Play, as the service reports it. A service that cannot report its settings is taken to
/// allow them: it refuses what its policy forbids itself, and Android's verifier refuses the
/// install whatever the command line was told.
fn policy_allows(client: &mut HostApiClient) -> (bool, bool) {
    client.android_settings().map_or((true, true), |report| {
        (
            report.install.alternative_stores_allowed,
            report.install.google_play_allowed,
        )
    })
}

/// Where microG or an alternative store stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreRow {
    pub store: alt_stores::Store,
    pub state: alt_stores::State,
    /// What stands in the way of installing it.
    pub blocked: Option<alt_stores::Block>,
    /// When microG was last installed or updated, in milliseconds since the Unix epoch; 0 for a
    /// store, and when it was not recorded.
    pub updated_unix_ms: i64,
}

/// Each store's row, from the apps installed in the user's Android, whether the organization's
/// policy allows the alternative stores and microG (`stores_allowed`), whether the user
/// installed Google Play, what Android has of the packages Google Play and microG both take, and
/// where microG stands as a part of the system.
pub fn store_rows(
    installed: &[dsa_host_core::tasks::AppInfo],
    stores_allowed: bool,
    google_play_installed: bool,
    play: &alt_stores::PlayPackages,
    microg: &alt_stores::MicrogSystem,
) -> Vec<StoreRow> {
    alt_stores::states(installed, play, microg)
        .into_iter()
        .map(|(store, state)| {
            let blocked = alt_stores::store_install_blocked(
                store.id,
                stores_allowed,
                google_play_installed,
                play,
            );
            StoreRow {
                updated_unix_ms: match store.role {
                    alt_stores::Role::Foundation => microg.updated_unix_ms,
                    alt_stores::Role::Store => 0,
                },
                store,
                state,
                blocked,
            }
        })
        .collect()
}

/// Where microG and each alternative store stand, as one JSON object: `stores`, in the order the
/// settings apps show them, each with its `id`, its `role` (`foundation` for microG, which is no
/// store, or `store`), its `name`, `package`, `homepage`, whether it is `installed`, its `version`,
/// and what stands in the way of installing it (`blocked_by`: `organization`, `google_play`, or
/// null) and why (`blocked_reason`). `restart_needed` and `user_app` are true for microG alone: it
/// is chosen or removed and Android's next start applies that, or it is an app of the user's that
/// installing makes a part of the system. `updated_unix_ms` says when microG was last installed or
/// updated, 0 where that is not known.
pub fn stores_json(rows: &[StoreRow]) -> Value {
    let stores: Vec<Value> = rows
        .iter()
        .map(|row| {
            use alt_stores::State;
            let (store, state, blocked) = (&row.store, &row.state, row.blocked);
            let version = match state {
                State::Installed { version }
                | State::UserApp { version }
                | State::WaitsForRestart { version } => version.as_str(),
                State::NotInstalled | State::LeavesAtRestart => "",
            };
            json!({
                "id": store.id.code(),
                "role": store.role.code(),
                "name": store.name,
                "package": store.package,
                "homepage": store.homepage,
                "installed": !matches!(state, State::NotInstalled | State::LeavesAtRestart),
                "restart_needed": matches!(
                    state,
                    State::WaitsForRestart { .. } | State::LeavesAtRestart
                ),
                "user_app": matches!(state, State::UserApp { .. }),
                "version": version,
                "updated_unix_ms": row.updated_unix_ms,
                "blocked_by": blocked.map(alt_stores::Block::code),
                "blocked_reason": blocked.map(alt_stores::Block::reason),
            })
        })
        .collect();
    json!({ "stores": stores })
}

/// Where microG and each alternative store stand, one line each, microG apart from the stores.
pub fn describe_stores(rows: &[StoreRow]) -> String {
    let mut lines = Vec::new();
    let mut role = None;
    for row in rows {
        let (store, state) = (&row.store, &row.state);
        if role.replace(store.role) != Some(store.role) {
            lines.push(
                match store.role {
                    alt_stores::Role::Foundation => {
                        "Replacement for Google services (dsa stores install microg):"
                    }
                    alt_stores::Role::Store => "Alternative stores (dsa stores install <store>):",
                }
                .to_string(),
            );
        }
        let what = match state {
            alt_stores::State::Installed { version } if !version.is_empty() => {
                format!("installed, {version}")
            }
            alt_stores::State::Installed { .. } => "installed".to_string(),
            alt_stores::State::NotInstalled => "not installed".to_string(),
            alt_stores::State::UserApp { version } => format!(
                "installed as an app, {version}, which may not wake sleeping apps for a push; dsa \
                 stores install microg makes it a part of the system and keeps its data"
            ),
            alt_stores::State::WaitsForRestart { version } => format!(
                "installed, {version}; restart Android to apply this (dsa stop --wait, then dsa \
                 start)"
            ),
            alt_stores::State::LeavesAtRestart => {
                "removed; restart Android to apply this (dsa stop --wait, then dsa start)"
                    .to_string()
            }
        };
        lines.push(format!("  {} ({}): {what}", store.name, store.id.code()));
        if row.updated_unix_ms > 0 {
            lines.push(format!("    last updated: {}", when(row.updated_unix_ms)));
        }
        if let Some(blocked) = row.blocked {
            lines.push(format!("    cannot be installed now: {}", blocked.reason()));
        }
    }
    lines.push(
        "A store is removed like any other app: dsa apps uninstall <package>. microG is a part of \
         the system: dsa stores remove microg"
            .into(),
    );
    lines.join("\n")
}

fn show_stores(invocation: &Invocation, rows: &[StoreRow], done: Option<&str>) -> String {
    if invocation.json {
        stores_json(rows).to_string()
    } else {
        match done {
            Some(done) => format!("{done}\n{}", describe_stores(rows)),
            None => describe_stores(rows),
        }
    }
}

/// Every store's row as the service and the running Android tell it.
fn current_store_rows(client: &mut HostApiClient) -> Result<Vec<StoreRow>, String> {
    let installed = client
        .installed_apps()
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let status = client.gapps().map_err(|e| e.to_string())?;
    let google_play = status.of(gapps::Kind::GooglePlay).package.is_some();
    let play = play_packages(client);
    let (stores_allowed, _) = policy_allows(client);
    Ok(store_rows(
        &installed,
        stores_allowed,
        google_play,
        &play,
        &status.microg(),
    ))
}

/// `dsa stores install <store>`: downloads the store's newest APKs from its official address
/// into a folder of its own, checks each one's package and signing certificate, and installs
/// them in order as `dsa install` does. The folder, with the downloads, is removed whatever
/// happens. microG is the service's to install, on the add-on disk as Google Play is.
fn install_store(
    invocation: &Invocation,
    client: HostApiClient,
    connector: &mut dyn Connector,
) -> Result<String, String> {
    let web = dsa_host_core::update::web(version());
    install_store_from(invocation, client, connector, &web)
}

/// [`install_store`], with `fetch` reading the web.
fn install_store_from(
    invocation: &Invocation,
    mut client: HostApiClient,
    connector: &mut dyn Connector,
    fetch: &dyn dsa_host_core::update::store::Fetch,
) -> Result<String, String> {
    let id = alt_stores::StoreId::parse(invocation.package.as_deref().unwrap_or_default())?;
    let store = id.store();
    // The organization's policy first, before Android is started for it, then for microG
    // Google Play, which needs Android running to tell; the order every host keeps.
    let (stores_allowed, _) = policy_allows(&mut client);
    if !stores_allowed {
        let block = alt_stores::Block::OrganizationStores;
        return Err(format!(
            "{} was not installed: {}",
            store.name,
            block.reason()
        ));
    }
    if id == alt_stores::StoreId::MicroG {
        let mut step = show_gapps_progress(invocation);
        let status = install_gapps_told(
            invocation,
            client,
            connector,
            gapps::Kind::Microg,
            &mut |news| {
                step(news);
                true
            },
        )?;
        let mut client = connect(connector, None, false, Duration::from_secs(10))?;
        let rows = current_store_rows(&mut client)?;
        let done = if status.microg().restart_needed {
            "Installed microG; it is a part of Android from its next start"
        } else {
            "microG is up to date"
        };
        return Ok(show_stores(invocation, &rows, Some(done)));
    }
    drop(client);
    if invocation.progress {
        println!("stage downloading");
    }
    let dir = user_tmp()?.join(format!("dsa-store-{}-{}", id.code(), std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let result = alt_stores::download(&store, fetch, &dir).and_then(|paths| {
        paths.into_iter().try_for_each(|path| {
            let mut install_as = invocation.clone();
            install_as.command = Command::Install;
            install_as.file = Some(path);
            install_as.package = None;
            install_as.json = false;
            let client = connect(connector, None, false, Duration::from_secs(10))?;
            install(&install_as, client, connector).map(drop)
        })
    });
    let _ = std::fs::remove_dir_all(&dir);
    result?;
    let mut client = connect(connector, None, false, Duration::from_secs(10))?;
    let mut rows = current_store_rows(&mut client).unwrap_or_default();
    if let Some(row) = rows.iter_mut().find(|row| row.store.id == id) {
        if row.state == alt_stores::State::NotInstalled {
            // The service's list may not have heard of the new app yet; it is installed.
            row.state = alt_stores::State::Installed {
                version: String::new(),
            };
        }
    }
    let done = format!("Installed {}", store.name);
    Ok(show_stores(invocation, &rows, Some(&done)))
}

/// `dsa stores remove microg`: takes microG out of the system from Android's next start, without
/// starting Android, as `dsa gapps remove` does. One that is an app of the user's is uninstalled.
fn remove_microg(invocation: &Invocation, mut client: HostApiClient) -> Result<String, String> {
    let status = client
        .remove_gapps_kind(gapps::Kind::Microg)
        .map_err(|e| e.to_string())?;
    let mut rows = current_store_rows(&mut client)?;
    let is_app = rows
        .iter()
        .any(|row| matches!(row.state, alt_stores::State::UserApp { .. }));
    let done = if is_app {
        for package in alt_stores::StoreId::MicroG.store().packages() {
            let outcome = client.uninstall_app(package).map_err(|e| e.to_string())?;
            let gone = outcome.uninstalled()
                || outcome.status == dsa_host_core::apps::UninstallStatus::NotInstalled;
            if !gone {
                return Err(format!(
                    "Android did not uninstall {package}: {}",
                    outcome.message
                ));
            }
        }
        rows = current_store_rows(&mut client)?;
        "Removed microG with its accounts and data"
    } else if status.microg().restart_needed || status.guest.is_none() {
        "Removed microG; Android's next start goes without it and deletes its accounts and data"
    } else {
        "microG is not installed"
    };
    Ok(show_stores(invocation, &rows, Some(done)))
}

/// Where ARM translation stands as one JSON object.
pub fn arm_translation_json(status: &ArmTranslationStatus) -> Value {
    let package_json = |package: &arm_translation::Package| {
        json!({
            "name": package.name,
            "version": package.version,
            "library": package.library,
            "abis": package.abis,
            "license": package.license,
        })
    };
    json!({
        "google_fetch_available": GOOGLE_FETCH_AVAILABLE,
        "package": status.package.as_ref().map(package_json),
        "default": status.default.as_ref().map(package_json),
        "translator": status.translator.as_ref().map(|translator| json!({
            "source": translator.source.as_str(),
            "name": translator.package.name,
            "version": translator.package.version,
            "license": translator.package.license,
        })),
        "enabled": status.enabled,
        "supported": status.translator.is_some(),
        "android": status.guest.as_ref().map(|guest| json!({
            "installed": guest.installed,
            "active": guest.active,
            "abilist": guest.abilist,
        })),
        "restart_needed": status.restart_needed,
    })
}

/// Where ARM translation stands, one fact per line, after `done` when an action was taken.
pub fn describe_arm_translation(status: &ArmTranslationStatus, done: Option<&str>) -> String {
    use arm_translation::Source;
    let mut lines: Vec<String> = done.map(str::to_string).into_iter().collect();
    let off = status.package.as_ref().or(status.default.as_ref());
    lines.push(match (&status.translator, off) {
        (Some(translator), _) => format!(
            "ARM apps: supported by {} {} ({}), {}",
            translator.package.name,
            translator.package.version,
            if translator.package.license.is_empty() {
                "licence not given"
            } else {
                &translator.package.license
            },
            match translator.source {
                Source::Default => "this Android's default translator",
                Source::User => "the package you installed",
                Source::Google => "Google's translator, which you installed",
            }
        ),
        (None, Some(package)) if !status.enabled => format!(
            "ARM apps: not supported ({} {} is turned off; dsa settings set arm-translation on)",
            package.name, package.version
        ),
        (None, _) => "ARM apps: not supported (no translation package is installed)".to_string(),
    });
    if let (Some(default), Some(_)) = (&status.default, &status.package) {
        lines.push(format!(
            "Default translator: {} {} (dsa arm-translation use-default goes back to it)",
            default.name, default.version
        ));
    }
    match &status.guest {
        Some(guest) => lines.push(format!(
            "Android installs apps for: {}{}",
            if guest.abilist.is_empty() {
                "(not known)"
            } else {
                &guest.abilist
            },
            if guest.active {
                " (translation is on in this boot)"
            } else {
                ""
            }
        )),
        None => lines.push("Android is not running".to_string()),
    }
    if status.restart_needed {
        lines.push("Restart Android to apply this (dsa stop --wait, then dsa start)".to_string());
    }
    lines.join("\n")
}

/// The Android major version this computer's Android runs: what the service says of its image,
/// or the newest this build supports when it does not say.
fn android_major(client: &mut HostApiClient) -> u32 {
    if let Ok(report) = client.android_versions() {
        if report.android_major > 0 {
            return report.android_major;
        }
    }
    let settings = client
        .settings(&dsa_host_core::android_api::SETTINGS_WIRE)
        .ok();
    let named = settings.and_then(|report| report.facts.guest_version);
    named
        .as_deref()
        .and_then(dsa_host_core::update::versions::major_of_version)
        .unwrap_or_else(dsa_host_core::update::versions::newest_major)
}

/// The version of this program. The installer build sets `DSA_VERSION` to the release's.
fn version() -> &'static str {
    option_env!("DSA_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// Asks on the terminal whether to download, after `notice`. No answer is no.
fn agree(notice: &str) -> bool {
    eprintln!("{notice}");
    eprint!("Download it and accept Google's terms? [y/N] ");
    let mut answer = String::new();
    if std::io::stdin().read_line(&mut answer).is_err() {
        return false;
    }
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// `dsa arm-translation fetch google`: finds the image for this computer's Android in Google's
/// list, asks (unless `--yes`), makes the package in a folder of its own and installs it. The
/// folder, with the download, is removed whatever happens.
fn fetch_google(
    invocation: &Invocation,
    mut client: HostApiClient,
    connector: &mut dyn Connector,
) -> Result<String, String> {
    if !GOOGLE_FETCH_AVAILABLE {
        return Err(
            "Android on this computer is ARM64 and runs ARM apps without a translator, so \
             there is no translator to fetch"
                .into(),
        );
    }
    let major = android_major(&mut client);
    let fetch = dsa_host_core::update::web(version());
    let repository = std::env::var("DSA_GOOGLE_REPOSITORY");
    let repository = repository.unwrap_or_else(|_| google::REPOSITORY.to_string());
    let image = google::find_image(&fetch, &repository, major)?;
    if !invocation.yes && !agree(&google_notice(&image)) {
        return Err(
            "Google's ARM translator was not downloaded, and nothing was changed. dsa \
             arm-translation fetch google --yes agrees to Google's terms without asking"
                .into(),
        );
    }
    let id = std::process::id();
    // The process ID between dashes keeps the folder while this run uses it.
    let base = user_tmp()?.join(format!("dsa-google-arm-translator-{id}-0"));
    let _ = std::fs::remove_dir_all(&base);
    let package = base.join("package");
    let quiet = invocation.json;
    let mut shown = None;
    let mut progress = |step: google::Progress| {
        if quiet {
            return;
        }
        match step {
            google::Progress::Downloading { done, total } => {
                let percent = (done * 100).checked_div(total).unwrap_or(100);
                if shown != Some(percent / 5) {
                    shown = Some(percent / 5);
                    eprint!("\rDownloading: {} of {} MiB", done >> 20, total >> 20);
                }
            }
            google::Progress::Extracting => eprintln!("\nTaking out the system partition"),
            google::Progress::Building => eprintln!("Taking out the translator's files"),
        }
    };
    // The download takes minutes; the connection is opened again for the install.
    drop(client);
    let work = base.join("download");
    let made = google::make_package(&fetch, &image, &work, &package, &mut progress);
    let installed = made.and_then(|_| {
        let client = connect(connector, None, false, Duration::from_secs(10))?;
        install_package(invocation, client, connector, &package)
    });
    let _ = std::fs::remove_dir_all(&base);
    installed
}

/// `dsa arm-translation use-default`: removes the package installed in place of the image's
/// default translator, so Android uses the default one from its next start. Refused where
/// there is no default translator, and changes nothing where it is already the one chosen.
fn use_default_translator(
    invocation: &Invocation,
    mut client: HostApiClient,
) -> Result<String, String> {
    let status = client.arm_translation().map_err(|e| e.to_string())?;
    let Some(default) = status.default.clone() else {
        return Err(if GOOGLE_FETCH_AVAILABLE {
            "this Android's image has no default ARM translator; dsa arm-translation install \
             <folder> or fetch google installs one"
                .into()
        } else {
            "Android on this computer is ARM64 and runs ARM apps without a translator, so it \
             has no default translator"
                .into()
        });
    };
    if status.package.is_none() {
        let done = format!(
            "Android already uses its default translator, {} {}",
            default.name, default.version
        );
        return Ok(show_arm_translation(invocation, &status, Some(&done)));
    }
    let status = client.remove_arm_translation().map_err(|e| e.to_string())?;
    let done = format!(
        "Android uses its default translator, {} {}, again; the package installed in its place \
         is removed",
        default.name, default.version
    );
    Ok(show_arm_translation(invocation, &status, Some(&done)))
}

fn show_arm_translation(
    invocation: &Invocation,
    status: &ArmTranslationStatus,
    done: Option<&str>,
) -> String {
    if invocation.json {
        arm_translation_json(status).to_string()
    } else {
        describe_arm_translation(status, done)
    }
}

/// The APK as it is read to be sent, saying how much of it has gone.
struct Progress<'a, F: Fn(&str)> {
    inner: &'a mut dyn std::io::Read,
    sent: u64,
    size: u64,
    shown: Option<u64>,
    step: &'a F,
}

impl<F: Fn(&str)> std::io::Read for Progress<'_, F> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buf)?;
        self.sent += read as u64;
        let percent = (self.sent * 100)
            .checked_div(self.size)
            .unwrap_or(100)
            .min(100);
        if self.shown != Some(percent) {
            self.shown = Some(percent);
            (self.step)(&format!("progress {percent}"));
            if percent == 100 {
                (self.step)("stage installing");
            }
        }
        Ok(read)
    }
}

/// What `dsa apk-info` says of an APK, as one JSON object.
pub fn apk_info_json(
    info: &ApkInfo,
    android: &str,
    installed: Option<&InstalledPackage>,
    kind: Option<InstallKind>,
) -> Value {
    let colour = |argb: Option<u32>| argb.map(|argb| format!("#{argb:08X}"));
    let vector = |vector: &Vector| {
        json!({
            "kind": "vector",
            "width": vector.width,
            "height": vector.height,
            "inset": vector.inset,
            "paths": vector.paths.iter().map(|path| json!({
                "data": path.data,
                "fill": colour(path.fill),
                "stroke": colour(path.stroke),
                "stroke_width": path.stroke_width,
                "even_odd": path.even_odd,
                "transform": path.transform,
            })).collect::<Vec<_>>(),
        })
    };
    let layer = |layer: &Layer| match layer {
        Layer::Image(png) => json!({ "kind": "image", "png": base64(png) }),
        Layer::Color(argb) => json!({ "kind": "color", "color": format!("#{argb:08X}") }),
        Layer::Vector(v) => vector(v),
        Layer::Unknown => json!({ "kind": "unknown" }),
    };
    let icon = match &info.icon {
        Some(Icon::Image(png)) => json!({ "kind": "image", "png": base64(png) }),
        Some(Icon::Vector(v)) => vector(v),
        Some(Icon::Adaptive {
            background,
            foreground,
        }) => json!({
            "kind": "adaptive",
            "background": layer(background),
            "foreground": layer(foreground),
        }),
        None => Value::Null,
    };
    json!({
        "package": info.package,
        "label": info.label,
        "version_code": info.version_code,
        "version_name": info.version_name,
        "min_sdk": info.min_sdk,
        "min_android": dsa_host_core::apk_info::permissions::android_version(info.min_sdk),
        "target_sdk": info.target_sdk,
        "target_android": dsa_host_core::apk_info::permissions::android_version(info.target_sdk),
        "size": info.size,
        "permissions": info.permissions.iter().map(|p| json!({
            "name": p.name,
            "description": p.description,
            "sensitive": p.sensitive,
        })).collect::<Vec<_>>(),
        "icon": icon,
        "signer": info.signer.as_ref().map(|signer| json!({
            "scheme": signer.scheme.name(),
            "sha256": signing::fingerprint(&signer.sha256()),
        })),
        "abis": info.abis,
        "android": android,
        "installed": installed.map(|installed| json!({
            "version_code": installed.version_code,
            "version_name": installed.version_name,
            "signers": installed
                .signer_sha256
                .iter()
                .map(|digest| signing::fingerprint(digest))
                .collect::<Vec<_>>(),
        })),
        "install": kind.map(InstallKind::code),
    })
}

/// What `dsa apk-info` prints of an APK for a person.
pub fn describe_apk(
    info: &ApkInfo,
    installed: Option<&InstalledPackage>,
    kind: Option<InstallKind>,
) -> String {
    let android = |sdk: u32| {
        dsa_host_core::apk_info::permissions::android_version(sdk)
            .map(|version| format!("Android {version} (API {sdk})"))
            .unwrap_or_else(|| format!("API {sdk}"))
    };
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{} ({})",
        info.label.as_deref().unwrap_or(&info.package),
        info.package
    );
    let _ = writeln!(
        out,
        "version {} ({})",
        info.version_name.as_deref().unwrap_or("-"),
        info.version_code
    );
    let _ = writeln!(
        out,
        "needs {}, made for {}",
        android(info.min_sdk),
        android(info.target_sdk)
    );
    let _ = writeln!(out, "{} bytes", info.size);
    match &info.signer {
        Some(signer) => {
            let _ = writeln!(
                out,
                "signed ({}) by SHA-256 {}",
                signer.scheme.name(),
                signing::fingerprint(&signer.sha256())
            );
        }
        None => {
            let _ = writeln!(out, "not signed; Android will not install it");
        }
    }
    if info.permissions.is_empty() {
        let _ = writeln!(out, "asks for no permissions");
    } else {
        let _ = writeln!(out, "asks for:");
        for permission in &info.permissions {
            let _ = writeln!(out, "  {} ({})", permission.description, permission.name);
        }
    }
    let _ = write!(
        out,
        "{}",
        match (kind, installed) {
            (None, _) => "Android is not running, so what it has of the app is not known".to_string(),
            (Some(InstallKind::New), _) => "not installed yet".to_string(),
            (Some(kind), Some(installed)) => format!(
                "installed: version {} ({}); {}",
                installed.version_name,
                installed.version_code,
                match kind {
                    InstallKind::Update => "this APK updates it",
                    InstallKind::Reinstall => "this APK installs the same version again",
                    InstallKind::Downgrade =>
                        "this APK is an older version, which Android does not install over it",
                    InstallKind::SignatureMismatch =>
                        "this APK is signed with another key, which Android does not install over it",
                    InstallKind::New => "",
                }
            ),
            (Some(_), None) => String::new(),
        }
    );
    out
}

/// Whether this computer's Android runs `arm64-v8a` code, natively or through its ARM
/// translator: what the running Android's ABI list says, or, while it is not running, whether
/// it starts with a translator.
pub fn runs_arm64(status: &ArmTranslationStatus) -> bool {
    match &status.guest {
        Some(guest) => native_abi::translates_arm64(&guest.abilist),
        None => status.translator.is_some(),
    }
}

/// `dsa apk-info`: reads the APK, and when Android runs, asks what it has of the package.
/// Never starts Android or the service.
fn apk_info(invocation: &Invocation, connector: &mut dyn Connector) -> Result<String, String> {
    let path = invocation
        .file
        .as_deref()
        .unwrap_or(std::path::Path::new(""));
    let (info, bundle) = read_install_file(path)?;
    let mut android = "unreachable";
    let mut installed = None;
    let mut kind = None;
    let mut device = None;
    let mut arm64 = None;
    // Whether the computer's install policy refuses the app, by the rule the guest's verifier
    // applies, so the install window shows the reason instead of starting.
    let mut refused_by_policy: Option<String> = None;
    if let Ok(mut client) = connect(connector, None, false, Duration::from_secs(5)) {
        if let Ok(report) = client.android_settings() {
            let signers: Vec<Vec<u8>> = info.signer.iter().map(|s| s.sha256()).collect();
            if let dsa_host_core::install_policy::Verdict::Refused(why) =
                dsa_host_core::install_policy::check_host_install(
                    &report.install.policy,
                    report.install.locks(),
                    &info.package,
                    info.label.as_deref().unwrap_or_default(),
                    &signers,
                )
            {
                refused_by_policy = Some(why);
            }
        }
        if bundle.is_some() {
            device = Some(bundle_device(Some(&mut client)));
        }
        arm64 = client
            .arm_translation()
            .ok()
            .map(|status| runs_arm64(&status));
        android = "stopped";
        if client
            .status()
            .is_ok_and(|status| matches!(status.state, SessionState::Active | SessionState::Dozing))
        {
            if let Ok(state) = client.package_state(&info.package) {
                android = "running";
                kind = Some(InstallKind::decide(
                    info.version_code,
                    &info.signers(),
                    state.as_ref(),
                ));
                installed = state;
            }
        }
    }
    let chosen = bundle.as_ref().map(|bundle| {
        let device = device.unwrap_or_else(|| bundle_device(None));
        (bundle, bundle.select(&device))
    });
    let chosen = chosen
        .as_ref()
        .map(|(bundle, selection)| (*bundle, selection));
    Ok(if invocation.json {
        let mut json = apk_info_json(&info, android, installed.as_ref(), kind);
        add_install_files(&mut json, &info, chosen);
        if let Value::Object(fields) = &mut json {
            fields.insert("runs_arm64".into(), json!(arm64));
            fields.insert("refused_by_policy".into(), json!(refused_by_policy));
        }
        json.to_string()
    } else {
        let mut text = describe_apk(&info, installed.as_ref(), kind);
        if let Some(why) = &refused_by_policy {
            let _ = write!(text, "\nNot installable on this computer: {why}");
        }
        if let Some((bundle, selection)) = chosen {
            let _ = write!(text, "\n{}", describe_bundle(bundle, selection));
        }
        text
    })
}

/// What `dsa apk-info` reads of the file at `path`: what the APK, or a bundle's base APK, says
/// of the app, and the bundle. A file named `.apk` is read as an APK; any other as what its
/// content says.
fn read_install_file(path: &std::path::Path) -> Result<(ApkInfo, Option<Bundle>), String> {
    let named_apk = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| dsa_host_core::apk::check_name(name).is_ok());
    if named_apk {
        let info = ApkInfo::read(path)?;
        // An app whose native code the guest cannot run is refused as `dsa install` refuses it.
        dsa_host_core::apk_bundle::check_native_code(path)
            .map_err(|refusal| describe_file_refusal(path, &refusal))?;
        return Ok((info, None));
    }
    let file = InstallFile::open(path, &user_tmp()?);
    match file.map_err(|refusal| describe_file_refusal(path, &refusal))? {
        InstallFile::Apk(_) => Ok((ApkInfo::read(path)?, None)),
        InstallFile::Bundle(bundle) => Ok((bundle.base.clone(), Some(*bundle))),
    }
}

/// Adds to `dsa apk-info`'s JSON what installing the file sends: the APKs, the expansion files
/// and their size, of the bundle and the files `selection` takes, or of the one APK.
pub fn add_install_files(json: &mut Value, info: &ApkInfo, chosen: Option<(&Bundle, &Selection)>) {
    let fields = match chosen {
        None => json!({
            "format": "apk",
            "apks": ["base.apk"],
            "split_count": 0,
            "obbs": [],
            "total_size": info.size,
            "install_abi": Value::Null,
        }),
        Some((bundle, selection)) => {
            let parts = bundle.parts(selection);
            let apks: Vec<&str> = parts
                .iter()
                .filter(|part| !part.obb)
                .map(|part| part.name.as_str())
                .collect();
            let obbs: Vec<&str> = parts
                .iter()
                .filter(|part| part.obb)
                .map(|part| part.name.as_str())
                .collect();
            json!({
                "format": bundle.format.code(),
                "split_count": apks.len().saturating_sub(1),
                "apks": apks,
                "obbs": obbs,
                "total_size": bundle.total_size(selection),
                "install_abi": selection.abi,
            })
        }
    };
    if let (Value::Object(json), Value::Object(fields)) = (json, fields) {
        json.extend(fields);
    }
}

/// What `dsa apk-info` says for a person of the files of a bundle an install sends.
pub fn describe_bundle(bundle: &Bundle, selection: &Selection) -> String {
    let parts = bundle.parts(selection);
    let apks = parts.iter().filter(|part| !part.obb).count();
    let obbs = parts.len() - apks;
    let mut text = format!(
        "a split-APK bundle (.{}): installs {apks} of its {} APKs (the base and {} splits)",
        bundle.format.code(),
        bundle.apks.len(),
        apks.saturating_sub(1)
    );
    if obbs > 0 {
        let _ = write!(text, " and {obbs} expansion files");
    }
    let _ = write!(text, ", {} bytes in all", bundle.total_size(selection));
    if let Some(abi) = &selection.abi {
        let _ = write!(text, ", for {abi}");
    }
    text
}

/// How long `dsa open` and `dsa share` wait for Android to start when it is not running:
/// as long as `dsa start --wait`.
const OPEN_START_TIMEOUT: Duration = START_TIMEOUT;

/// `dsa open` and `dsa share`: reads the file, makes sure Android runs (and, on Windows, the
/// window manager that shows the app Android opens it in), then sends the file.
fn open_file(
    invocation: &Invocation,
    mut client: HostApiClient,
    connector: &mut dyn Connector,
) -> Result<String, String> {
    let path = invocation
        .file
        .as_deref()
        .unwrap_or(std::path::Path::new(""));
    let action = if invocation.command == Command::Share {
        FileAction::Send
    } else {
        FileAction::View
    };
    // A file that cannot be sent is refused before Android is started for it.
    let file = FileTransfer::read(path, action)?;
    #[cfg(windows)]
    if invocation.endpoint.is_none() {
        ensure_window_manager()?;
    }
    client
        .ensure_running(OPEN_START_TIMEOUT, || status_watch(&mut *connector), |_| {})
        .map_err(|e| format!("Android did not start: {e}"))?;
    drop(client);
    connect(connector, None, false, Duration::from_secs(10))?
        .open_file(&file)
        .map_err(|e| e.to_string())?;
    Ok(format!(
        "Android asks which app to {} {} with",
        if action == FileAction::Send {
            "share"
        } else {
            "open"
        },
        file.name
    ))
}

/// The task of `package` that `dsa tap` presses in: its focused task, else its newest.
pub fn tap_task<'a>(list: &'a TaskList, package: &str) -> Option<&'a Task> {
    dsa_host_core::tasks::app_task(&list.tasks, package)
}

/// Presses and releases at the invocation's point in a task of its package, through the local
/// API. The window is told first, so the input trace has the press.
fn tap(invocation: &Invocation, mut client: HostApiClient) -> Result<String, String> {
    let package = invocation.package.as_deref().unwrap_or_default();
    let (x, y) = invocation.point.unwrap_or_default();
    let gesture = invocation.tap.gesture((x as f32, y as f32))?;
    let task = app_screen::app_task(&mut client, package)?;
    let steps = app_screen::steps(&mut client, &task, invocation.tap.space, &gesture)?;
    let task_id = task.task_id;
    let traced = steps.first().is_some_and(|step| {
        let at = (step.event.x.round() as u32, step.event.y.round() as u32);
        trace_press(task_id, at)
    });
    let mut stream = client.stream_input().map_err(|e| e.to_string())?;
    app_screen::send_steps(&mut stream, &steps).map_err(|e| e.to_string())?;
    Ok(if invocation.json {
        json!({ "task_id": task_id, "x": x, "y": y, "traced": traced }).to_string()
    } else {
        format!(
            "Tapped task {task_id} of {package} at ({x}, {y}){}",
            if traced { ", traced" } else { "" }
        )
    })
}

/// Tells the task's window that a press is coming, for the input trace. Whether it took it.
#[cfg(windows)]
fn trace_press(task_id: i32, point: (u32, u32)) -> bool {
    dsa_host_windows::compositor::window_marks::trace_press(task_id, point)
}

#[cfg(not(windows))]
fn trace_press(_task_id: i32, _point: (u32, u32)) -> bool {
    false
}

/// When a launched app's window showed its first frame, from the launch request.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FirstFrame {
    pub task_id: i32,
    /// From the request to the service's answer.
    pub request: Duration,
    /// From the request to the window presenting its first frame.
    pub presented: Duration,
    /// From the request to the vertical blank that frame was shown at, when known.
    pub shown: Option<Duration>,
}

impl FirstFrame {
    /// The times, each on the host clock, as times from the request at `start`.
    pub fn since(
        task_id: i32,
        start: Duration,
        answered: Duration,
        presented: Duration,
        shown: Option<Duration>,
    ) -> FirstFrame {
        FirstFrame {
            task_id,
            request: answered.saturating_sub(start),
            presented: presented.saturating_sub(start),
            shown: shown.map(|shown| shown.saturating_sub(start)),
        }
    }
}

/// A time in milliseconds, to a tenth.
fn tenths_ms(time: Duration) -> f64 {
    (time.as_secs_f64() * 10_000.0).round() / 10.0
}

/// What `dsa launch --wait-first-frame` prints.
pub fn describe_first_frame(package: &str, frame: &FirstFrame) -> String {
    let shown = match frame.shown {
        Some(shown) => format!("shown after {:.1} ms", tenths_ms(shown)),
        None => "not known to be shown (the window's swapchain gives no frame statistics)".into(),
    };
    format!(
        "{package} (task {}): first frame presented after {:.1} ms, {shown}; the launch \
         request was answered after {:.1} ms",
        frame.task_id,
        tenths_ms(frame.presented),
        tenths_ms(frame.request)
    )
}

/// What `dsa launch --wait-first-frame --json` prints.
pub fn first_frame_json(package: &str, frame: &FirstFrame) -> Value {
    json!({
        "package": package,
        "task_id": frame.task_id,
        "request_ms": tenths_ms(frame.request),
        "first_frame_ms": tenths_ms(frame.presented),
        "first_shown_ms": frame.shown.map(tenths_ms),
    })
}

/// How long `dsa launch --wait-first-frame` waits for a presented frame to be said to be shown.
#[cfg(windows)]
const SHOWN_WAIT: Duration = Duration::from_secs(2);

/// On Windows, passes the right to take the foreground that this command has from the user's
/// terminal or launch to the window manager alone, which passes it to the window host that
/// opens the window this command asks for.
fn allow_foreground() {
    #[cfg(windows)]
    dsa_host_windows::foreground::pass_to_window_manager();
}

/// Launches `package` and waits until a window of it opened after this started has presented
/// its first frame and that frame was shown.
///
/// The windows are read again only when one of them says something new about itself (its
/// task, its first frame presented or shown: [`MarksChanged`]), and the service is asked for
/// the tasks only when a new window shows a task not asked about yet. The command's time limit,
/// and once a frame was presented the time to hear it was shown, are the wait's only
/// deadlines.
///
/// [`MarksChanged`]: dsa_host_windows::compositor::window_marks::MarksChanged
#[cfg(windows)]
fn launch_and_wait_first_frame(
    invocation: &Invocation,
    mut client: HostApiClient,
    package: &str,
) -> Result<String, String> {
    use dsa_host_windows::compositor::log::host_clock;
    use dsa_host_windows::compositor::window_marks::{
        marks_changed, read_time, task_windows, MarksChanged, FIRST_FRAME_PROPERTY,
        FIRST_SHOWN_PROPERTY,
    };
    let marks: MarksChanged = marks_changed()?;
    let before: Vec<isize> = task_windows().into_iter().map(|(hwnd, _)| hwnd).collect();
    let start = host_clock();
    allow_foreground();
    client.launch_app(package).map_err(|e| e.to_string())?;
    let answered = host_clock();
    let deadline = Instant::now() + invocation.timeout;
    // The app's tasks, and every task the service was asked about.
    let mut tasks: Vec<i32> = Vec::new();
    let mut asked: Vec<i32> = Vec::new();
    let mut presented_at: Option<Instant> = None;
    loop {
        marks.arm();
        let fresh: Vec<(isize, i32)> = task_windows()
            .into_iter()
            .filter(|(hwnd, _)| !before.contains(hwnd))
            .collect();
        if fresh.iter().any(|(_, task_id)| !asked.contains(task_id)) {
            let listed = client.tasks().map_err(|e| e.to_string())?.tasks;
            tasks = listed
                .iter()
                .filter(|task| task.package_name == package)
                .map(|task| task.task_id)
                .collect();
            asked.extend(fresh.iter().map(|(_, task_id)| *task_id));
        }
        for (hwnd, task_id) in fresh {
            if !tasks.contains(&task_id) {
                continue;
            }
            let Some(presented) = read_time(hwnd, FIRST_FRAME_PROPERTY) else {
                continue;
            };
            if presented < start {
                continue;
            }
            let shown = read_time(hwnd, FIRST_SHOWN_PROPERTY);
            let waited = presented_at.get_or_insert_with(Instant::now).elapsed();
            if shown.is_some() || waited >= SHOWN_WAIT {
                let frame = FirstFrame::since(task_id, start, answered, presented, shown);
                return Ok(if invocation.json {
                    first_frame_json(package, &frame).to_string()
                } else {
                    describe_first_frame(package, &frame)
                });
            }
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "no new window of {package} presented a frame within {} seconds",
                invocation.timeout.as_secs()
            ));
        }
        let until = presented_at.map_or(deadline, |at| (at + SHOWN_WAIT).min(deadline));
        marks.wait_until(until);
    }
}

#[cfg(not(windows))]
fn launch_and_wait_first_frame(
    _invocation: &Invocation,
    _client: HostApiClient,
    package: &str,
) -> Result<String, String> {
    Err(format!(
        "dsa launch {package} --wait-first-frame needs the Windows host, whose windows say \
         when their first frame came"
    ))
}

/// Starts this session's window manager when it is not running, as opening an app does.
#[cfg(windows)]
fn ensure_window_manager() -> Result<(), String> {
    use dsa_host_windows::app_window::launch::{
        ensure_window_manager, pipe_exists, run_program, window_manager_path, START_WINDOW_MANAGER,
    };
    use dsa_host_windows::compositor::{current_session, hosts::pipe_name};
    let pipe = pipe_name(current_session());
    let program = std::env::current_exe().ok();
    ensure_window_manager(
        &mut dsa_host_windows::pipe::PipeStarts::new(&pipe),
        || pipe_exists(&pipe),
        || match window_manager_path(program.as_deref()) {
            Some(window_manager) => run_program(&window_manager, ""),
            None => Err("the DSA Window Manager is not installed".into()),
        },
        START_WINDOW_MANAGER,
    )
}

/// Runs `invocation` against the service `connector` reaches. Returns what to print.
pub fn run(invocation: &Invocation, connector: &mut dyn Connector) -> Result<String, String> {
    let starter = default_starter(invocation.endpoint.as_deref());
    run_with_starter(invocation, connector, starter.as_deref())
}

/// Runs `invocation` against the service `connector` reaches, using `starter` to start it
/// if stopped.
pub fn run_with_starter(
    invocation: &Invocation,
    connector: &mut dyn Connector,
    starter: Option<&dyn ServiceStarter>,
) -> Result<String, String> {
    if invocation.app_screen.is_some() {
        return app_screen::run(invocation, &mut || {
            connect(connector, starter, true, Duration::from_secs(10))
        });
    }
    if invocation.command == Command::ApkInfo {
        return apk_info(invocation, connector);
    }
    if invocation.command == Command::AndroidInstallImage {
        return android_install_image(invocation);
    }
    // Neither asks the service: the plan is core's words, and the change is made here, as an
    // administrator, never by the service.
    if invocation.command == Command::VirtualizationPlan {
        return Ok(virtualization_plan(invocation));
    }
    if invocation.command == Command::VirtualizationFix {
        let (said, code) = virtualization_fix(invocation);
        return if code == 0 { Ok(said) } else { Err(said) };
    }
    // Neither asks the service: WinFsp is the computer's, and installing it takes an
    // administrator, never the service.
    if invocation.command == Command::FilesWinFsp {
        return winfsp(invocation);
    }
    if invocation.command == Command::FilesInstallWinFsp {
        return install_winfsp();
    }
    if invocation.command == Command::Gpus {
        let mut gpus = gpus_json();
        gpus["vulkan"] = vulkan_json();
        return Ok(if invocation.json {
            gpus.to_string()
        } else if gpus["vulkan"].is_null() {
            describe_gpus(&gpus)
        } else {
            format!(
                "{}\n{}",
                describe_gpus(&gpus),
                describe_vulkan(&gpus["vulkan"])
            )
        });
    }
    if invocation.command == Command::Status && invocation.watch {
        watch_status(invocation, connector);
    }
    if invocation.command == Command::Memory && invocation.watch {
        watch_memory(invocation, connector);
    }
    // Stopping or freezing needs an Android that runs, so neither starts the service.
    let can_start =
        !invocation.no_start && !matches!(invocation.command, Command::Stop | Command::Freeze);
    let mut client = connect(connector, starter, can_start, Duration::from_secs(10))?;
    let show = |status: &Status| {
        if invocation.json {
            status_json(status).to_string()
        } else {
            describe(status)
        }
    };
    let status = match invocation.command {
        Command::Status => client.status(),
        Command::Start => client.start(),
        Command::Stop => client.stop(),
        Command::Freeze => client.freeze(),
        Command::Update => return update(invocation, client, connector),
        Command::Launch => {
            let package = invocation.package.as_deref().unwrap_or_default();
            if invocation.wait_first_frame {
                return launch_and_wait_first_frame(invocation, client, package);
            }
            allow_foreground();
            client.launch_app(package).map_err(|e| e.to_string())?;
            return Ok(if invocation.json {
                json!({ "package": package }).to_string()
            } else {
                format!("Launching {package}")
            });
        }
        Command::Tap => return tap(invocation, client),
        Command::StopApp => {
            let package = invocation.package.as_deref().unwrap_or_default();
            client.stop_app(package).map_err(|e| e.to_string())?;
            return Ok(format!("Stopping {package} and giving its memory back"));
        }
        Command::Install => return install(invocation, client, connector),
        Command::ArmTranslationStatus => {
            let status = client.arm_translation().map_err(|e| e.to_string())?;
            return Ok(show_arm_translation(invocation, &status, None));
        }
        Command::ArmTranslationInstall => {
            return install_arm_translation(invocation, client, connector);
        }
        Command::ArmTranslationFetchGoogle => {
            return fetch_google(invocation, client, connector);
        }
        Command::ArmTranslationRemove => {
            let status = client.remove_arm_translation().map_err(|e| e.to_string())?;
            let done = match &status.default {
                Some(default) => format!(
                    "Removed the ARM translation package; Android uses its default translator, \
                     {} {}, again",
                    default.name, default.version
                ),
                None => "Removed the ARM translation package".to_string(),
            };
            return Ok(show_arm_translation(invocation, &status, Some(&done)));
        }
        Command::ArmTranslationUseDefault => return use_default_translator(invocation, client),
        Command::GappsStatus => {
            let status = client.gapps().map_err(|e| e.to_string())?;
            // The organization's policy, and Android, when it runs, says whether microG stands
            // in Google Play's way.
            let (_, google_play_allowed) = policy_allows(&mut client);
            let blocked = gapps_blocked(&mut client, google_play_allowed, &status);
            let status = status.of(gapps::Kind::GooglePlay);
            return Ok(show_gapps(invocation, &status, blocked, None));
        }
        Command::GappsInstall => return install_gapps(invocation, client, connector),
        Command::StoresStatus => {
            let rows = current_store_rows(&mut client)?;
            return Ok(show_stores(invocation, &rows, None));
        }
        Command::StoresInstall => return install_store(invocation, client, connector),
        Command::FirstSetup => return first_setup::run(invocation, client, connector),
        Command::StoresRemove => return remove_microg(invocation, client),
        Command::GappsRemove => return remove_gapps(invocation, client),
        Command::WidevineStatus => {
            let status = client.widevine().map_err(|e| e.to_string())?;
            return Ok(show_widevine(invocation, &status, None));
        }
        Command::WidevineInstall => return install_widevine(invocation, client, connector),
        Command::WidevineRemove => {
            let status = client.remove_widevine().map_err(|e| e.to_string())?;
            let done = "Removed Widevine and the device certificates it kept";
            return Ok(show_widevine(invocation, &status, Some(done)));
        }
        Command::Widgets => return widgets(invocation, client, connector),
        Command::Apps => return apps(invocation, client, connector),
        Command::Background => return background(invocation, client),
        Command::AppWindow => return app_window(invocation, client),
        Command::Games => return games(invocation, client, connector),
        Command::Gamepads => {
            let action = invocation
                .gamepads
                .clone()
                .unwrap_or(game_controls::GamepadsAction::List);
            return game_controls::gamepads(invocation, client, action);
        }
        Command::KeyMap => {
            let action = invocation
                .keymap
                .clone()
                .unwrap_or(game_controls::KeyMapAction::List);
            return game_controls::keymap(invocation, client, action);
        }
        Command::Key => {
            let press = invocation
                .key
                .clone()
                .ok_or_else(|| game_controls::KEY_USAGE.to_string())?;
            return game_controls::press_key(invocation, client, press);
        }
        Command::Open | Command::Share => {
            return open_file(invocation, client, connector);
        }
        Command::Tasks => {
            let list = client.tasks().map_err(|e| e.to_string())?;
            return Ok(if invocation.json {
                tasks_json(&list).to_string()
            } else {
                describe_tasks(&list)
            });
        }
        Command::Settings => return settings(invocation, &mut client),
        Command::Files | Command::FilesOpen => return android_files(invocation, &mut client),
        Command::Network => {
            let report = client.android_settings().map_err(|e| e.to_string())?;
            return Ok(if invocation.json {
                network_json(report.network.as_ref()).to_string()
            } else {
                describe_network(&report)
            });
        }
        Command::ResetData => return reset_data(invocation, &mut client),
        Command::BackupStatus
        | Command::BackupOn
        | Command::BackupOff
        | Command::BackupNow
        | Command::BackupRestore
        | Command::BackupKeyShow
        | Command::BackupKeyImport
        | Command::BackupKeyExport
        | Command::BackupKeyRestore => return backup(invocation, &mut client, connector),
        Command::AndroidVersion | Command::AndroidUse => {
            return android_version(invocation, &mut client)
        }
        Command::AndroidRestart => return android_restart(invocation, &mut client, connector),
        Command::Memory => {
            let memory = client.memory().map_err(|e| e.to_string())?;
            return Ok(if invocation.json {
                memory_json(&memory).to_string()
            } else {
                memory.to_string().trim_end().to_string()
            });
        }
        Command::Logcat => {
            let filter = invocation.log_filter.clone().unwrap_or_default();
            let stdout = std::io::stdout();
            let mut out = stdout.lock();
            return logs::logcat(client, &filter, invocation.dump, invocation.json, &mut out);
        }
        Command::LogsCollect | Command::MemorySnapshot => {
            let path = invocation.output.clone().unwrap_or_default();
            return logs::collect(client, &path);
        }
        Command::Tree
        | Command::Screenshot
        | Command::Drag
        | Command::Move
        | Command::Scroll
        | Command::Text
        | Command::Mcp
        | Command::Gpus
        | Command::FilesWinFsp
        | Command::FilesInstallWinFsp
        | Command::ApkInfo
        | Command::AndroidInstallImage
        | Command::VirtualizationPlan
        | Command::VirtualizationFix => {
            unreachable!("answered before connecting")
        }
    }
    .map_err(|e| e.to_string())?;
    if invocation.command == Command::Status {
        // How Android's KeyMint root key is sealed here, from a service that says.
        let keymint = client.key_protection().ok();
        return Ok(if invocation.json {
            let mut value = status_json(&status);
            value["keymint_key"] = keymint.as_ref().map(keymint_key_json).into();
            value.to_string()
        } else {
            match &keymint {
                Some(keymint) => {
                    format!("{}\n{}", describe(&status), describe_keymint_key(keymint))
                }
                None => describe(&status),
            }
        });
    }
    if !invocation.wait || invocation.command == Command::Freeze {
        return Ok(show(&status));
    }
    let deadline = Instant::now() + invocation.timeout;
    // The service answers a start once the session has moved on, so a Stopped answer
    // means the start has already failed. A Stalled Android still runs and becomes Active
    // once what held it up is done (a first boot compiles every app), so the wait goes on
    // until its own time limit, whose message carries the problem.
    let (done, failed): (&[SessionState], &[SessionState]) = match invocation.command {
        Command::Start => (
            &[SessionState::Active, SessionState::Dozing],
            &[SessionState::Stopped],
        ),
        _ => (&[SessionState::Stopped], &[]),
    };
    let goal = if invocation.command == Command::Start {
        "started"
    } else {
        "stopped"
    };
    let mut status = status;
    let mut watch = None;
    loop {
        if done.contains(&status.state) {
            return Ok(show(&status));
        }
        if failed.contains(&status.state) {
            return Err(format!("Android did not start: {}", describe(&status)));
        }
        // The watch tells the state at once, then each change; the time limit bounds the wait.
        if watch.is_none() {
            watch = Some(status_watch(&mut *connector).map_err(|e| e.to_string())?);
        }
        let Some(watching) = watch.as_mut() else {
            unreachable!("the watch was just opened");
        };
        status = match watching.next_status(deadline) {
            Ok(status) => status,
            Err(ClientError::Transport(TransportError::Timeout)) => {
                return Err(format!(
                    "Android has not {goal} after {} seconds: {}",
                    invocation.timeout.as_secs(),
                    describe(&status)
                ))
            }
            Err(other) => return Err(other.to_string()),
        };
    }
}

/// `dsa status --watch`: prints each line [`follow_status_json`] gives, and ends the process
/// once its output is closed.
fn watch_status(invocation: &Invocation, connector: &mut dyn Connector) -> ! {
    use std::io::Write;
    follow_status_json(invocation.endpoint.as_deref(), connector, |line| {
        let mut out = std::io::stdout().lock();
        if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
            // Whoever read the lines has gone.
            std::process::exit(0);
        }
    });
    std::process::exit(0)
}

/// Follows the service at the platform's usual place, or at `endpoint`, through `connector`,
/// and hands `said` one JSON value for each thing its watch of the status says, for as long as
/// the process runs: the status when each watch begins and at each change
/// (`"event": "status"`, with what `dsa status --json` prints and `vm_id`), a save of settings
/// or a move of adb auto-connect (`"event": "settings"`), a change of the Android versions
/// (`"event": "android_versions"`), and that the service cannot be reached
/// (`"event": "unreachable"`, with `reason`). Between watches it waits for the service to
/// start listening; nothing in it runs on a timer, and it never starts the service. The Linux
/// settings app runs it on a thread of its own; `dsa status --watch` prints it.
pub fn follow_status_json(
    endpoint: Option<&str>,
    connector: &mut dyn Connector,
    mut said: impl FnMut(Value),
) {
    let mut starts = service_starts(endpoint);
    let forever = dsa_transport::Stop::new();
    let connector = std::cell::RefCell::new(connector);
    let said = std::cell::RefCell::new(&mut said);
    dsa_host_core::follower::follow_status(
        &forever,
        &mut *starts,
        || {
            HostApiClient::connect(*connector.borrow_mut(), &build(), Duration::from_secs(10))
                .map_err(|why| why.to_string())
        },
        |news| {
            let line = match news {
                StatusNews::Status(now) => {
                    let mut line = status_json(&now.status());
                    line["event"] = "status".into();
                    line["vm_id"] = now.vm_id.into();
                    line
                }
                StatusNews::SettingsChanged => json!({ "event": "settings" }),
                StatusNews::VersionsChanged => json!({ "event": "android_versions" }),
            };
            (*said.borrow_mut())(line);
        },
        |why| (*said.borrow_mut())(json!({ "event": "unreachable", "reason": why })),
    );
}

/// How often `dsa memory --watch` reads the figures no event tells: the working sets of the
/// host processes that run the user's Android. No OS tells a program when another process's
/// working set changes: Windows gives it only when asked (`GetProcessMemoryInfo`), Linux only in files read on demand (`/proc/<pid>/status`,
/// `smaps_rollup`), and macOS only through `proc_pid_rusage`; none has a notification of it.
/// So a page that shows them reads them at the rate it shows them, Task Manager's normal
/// update speed, and only while it is seen (the settings apps run the watch only then).
/// Everything else the report holds is pushed by the service as it changes.
pub const MEMORY_SAMPLE_EVERY: Duration = Duration::from_secs(1);

/// `dsa memory --watch`: prints each line [`follow_memory_json`] gives, and ends the process
/// once its output is closed.
fn watch_memory(invocation: &Invocation, connector: &mut dyn Connector) -> ! {
    use std::io::Write;
    let forever = dsa_transport::Stop::new();
    follow_memory_json(
        invocation.endpoint.as_deref(),
        connector,
        &forever,
        |line| {
            let mut out = std::io::stdout().lock();
            if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
                // Whoever read the lines has gone.
                std::process::exit(0);
            }
        },
    );
    std::process::exit(0)
}

/// Follows the memory of the caller's Android through the service at the platform's usual
/// place, or at `endpoint`, until `stop`, and hands `said` the report (what `dsa memory
/// --json` prints, with `"event": "memory"`) each time it differs from the last one said, an
/// answer the service refused (`"event": "error"`, with `reason`), and that the service cannot
/// be reached (`"event": "unreachable"`, with `reason`).
///
/// It reads the report once a watch of the memory begins (asking the guest for a new report),
/// then once each time the watch says the report changed (a new report of the guest's
/// memory, a change of state, an app window opened or
/// closed), and every [`MEMORY_SAMPLE_EVERY`] for the host processes' working sets, which no
/// event tells. Between connections it waits for the service to start listening, as every
/// follower does, and it never starts the service. A settings app follows it while its
/// memory page is seen, and ends it when the page is not.
pub fn follow_memory_json(
    endpoint: Option<&str>,
    connector: &mut dyn Connector,
    stop: &dsa_transport::Stop,
    mut said: impl FnMut(Value),
) {
    let mut starts = service_starts(endpoint);
    let mut reach = dsa_host_core::follower::Reconnect::new(&mut *starts);
    while reach.next(stop) {
        let opened = HostApiClient::connect(&mut *connector, &build(), Duration::from_secs(10))
            .and_then(|client| {
                let watch =
                    HostApiClient::connect(&mut *connector, &build(), Duration::from_secs(10))?
                        .watch_memory()?;
                Ok((client, watch))
            });
        let (mut client, mut watch) = match opened {
            Ok(opened) => opened,
            Err(why) => {
                said(json!({ "event": "unreachable", "reason": why.to_string() }));
                continue;
            }
        };
        // The stop ends the wait on the watch at once.
        let _closing = watch.closer().ok().map(|closer| stop.close_on_stop(closer));
        let mut told: Option<MemorySnapshot> = None;
        let mut reading = read_memory_once(&mut client, true, &mut told, stop, &mut said);
        let mut sample = Instant::now() + MEMORY_SAMPLE_EVERY;
        while reading {
            let left = sample.saturating_duration_since(Instant::now());
            match watch.next(left) {
                // Word of a change: read it now.
                Ok(true) => {}
                // Time to read the working sets again.
                Ok(false) => sample = Instant::now() + MEMORY_SAMPLE_EVERY,
                Err(why) => {
                    if !stop.is_stopped() {
                        said(json!({ "event": "unreachable", "reason": why.to_string() }));
                    }
                    break;
                }
            }
            if stop.is_stopped() {
                return;
            }
            reading = read_memory_once(&mut client, false, &mut told, stop, &mut said);
        }
        reach.ended();
    }
}

/// Reads the memory report once for [`follow_memory_json`], asking the guest for a new report
/// when `fresh`, and hands `said` what changed since `told`. False once the connection ended.
fn read_memory_once(
    client: &mut HostApiClient,
    fresh: bool,
    told: &mut Option<MemorySnapshot>,
    stop: &dsa_transport::Stop,
    said: &mut impl FnMut(Value),
) -> bool {
    let read = if fresh {
        client.memory()
    } else {
        client.last_memory()
    };
    match read {
        Ok(now) => {
            if told.as_ref() != Some(&now) {
                let mut line = memory_json(&now);
                line["event"] = "memory".into();
                said(line);
                *told = Some(now);
            }
            true
        }
        Err(why @ ClientError::Service { .. }) => {
            said(json!({ "event": "error", "reason": why.to_string() }));
            *told = None;
            true
        }
        Err(why) => {
            if !stop.is_stopped() {
                said(json!({ "event": "unreachable", "reason": why.to_string() }));
            }
            false
        }
    }
}

/// What tells `dsa status --watch` that the service at the platform's usual place, or at
/// `endpoint`, has begun listening.
pub fn service_starts(endpoint: Option<&str>) -> Box<dyn dsa_host_core::follower::ServiceStarts> {
    #[cfg(windows)]
    {
        // The installed service's start is told by the Service Control Manager; a pipe of
        // another name (a service run in a console, a test's) by its listener's event.
        match endpoint
            .map(str::to_string)
            .or_else(|| std::env::var("DSA_PIPE").ok())
        {
            Some(name) => Box::new(dsa_host_windows::pipe::PipeStarts::new(&name)),
            None => Box::new(dsa_host_windows::scm::ServiceStartWatch::new(
                dsa_host_windows::scm::SERVICE_NAME,
            )),
        }
    }
    #[cfg(unix)]
    {
        let path = endpoint
            .map(str::to_string)
            .or_else(|| std::env::var("DSA_SOCKET").ok())
            .map(std::path::PathBuf::from)
            .or_else(|| default_socket().ok());
        match path {
            Some(path) => Box::new(dsa_host_unix::socket_starts::SocketStarts::new(path)),
            None => Box::new(dsa_host_core::follower::NoStarts),
        }
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = endpoint;
        Box::new(dsa_host_core::follower::NoStarts)
    }
}

/// The connector for the platform's usual place, or for `endpoint`.
pub fn connector(endpoint: Option<&str>) -> Result<Box<dyn Connector>, String> {
    #[cfg(windows)]
    {
        let name = endpoint
            .map(str::to_string)
            .or_else(|| std::env::var("DSA_PIPE").ok())
            .unwrap_or_else(|| "dsa-host".into());
        Ok(Box::new(dsa_host_windows::pipe::NamedPipeConnector {
            name,
        }))
    }
    #[cfg(unix)]
    {
        let path = match endpoint
            .map(str::to_string)
            .or_else(|| std::env::var("DSA_SOCKET").ok())
        {
            Some(path) => std::path::PathBuf::from(path),
            None => default_socket()?,
        };
        Ok(Box::new(dsa_host_unix::socket::UnixLocalConnector { path }))
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = endpoint;
        Err("this platform has no DSA service".into())
    }
}

/// The `tmp` folder in the DSA folder of the user `dsa` runs as, where the files it cannot
/// avoid making go: unpacked APKs of a bundle, a download being taken apart.
fn user_tmp() -> Result<std::path::PathBuf, String> {
    #[cfg(windows)]
    {
        dsa_host_windows::paths::UserRoot::current()
            .map(|root| root.tmp())
            .ok_or_else(|| {
                "Windows did not say where your folders are, so DSA has no folder of yours".into()
            })
    }
    #[cfg(unix)]
    {
        use dsa_host_unix::paths::{current_user_tmp, Layout};
        let layout = if cfg!(target_os = "macos") {
            Layout::MacOs
        } else {
            Layout::Linux
        };
        current_user_tmp(layout)
    }
    #[cfg(not(any(windows, unix)))]
    {
        Err("this platform has no DSA folders".into())
    }
}

#[cfg(unix)]
fn default_socket() -> Result<std::path::PathBuf, String> {
    if cfg!(target_os = "macos") {
        let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
        Ok(std::path::PathBuf::from(home).join("Library/Application Support/DSA/host.sock"))
    } else {
        Ok("/run/dsa/host.sock".into())
    }
}
