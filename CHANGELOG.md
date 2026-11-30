# Changelog

## v1.1.0 (2026-11-30)

The first feature release after 1.0, focused on memory, windows across monitors, and the
apps and screens Android shows.

### Memory
- Android gives more of its idle memory back to Windows: the idle reclaim repeats after the
  last app closes, an idle VM's working set is emptied every minute, and pages that stay
  cold in compressed memory are written to an encrypted disk of their own.
- With apps open, Android keeps less file cache and moves cold app memory into compressed
  memory, and it backs off when an app reads that memory straight back, so shown apps stay
  smooth.
- The VM grows only for a need that reclaim and compressed memory cannot absorb.
- A smaller guest kernel and image: the kernel is sized for the VM, Google Play services'
  Bluetooth, location assistance and debug services stay off, and an Android service that
  kept waking the idle guest is no longer started.
- Graphics memory goes back sooner: idle windows, closed apps and idle WebViews free their
  GPU memory, each window uses smaller buffers, stalled video decoders are released, the
  host composes video itself, and the window manager and renderer let go of the GPU while no
  window is open.
- An app's window program no longer makes a GPU device of its own, and a minimized window
  gives its memory back.
- Desktop widgets that draw the same either way are drawn without the GPU.
- DSA holds next to nothing while Android is stopped.
- The DSA settings app and the APK installer use much less memory.
- `dsa memory` counts every DSA process once and names more of Android's memory,
  `dsa memory snapshot -o <file.zip>` saves one moment's memory for a report, and every row
  of the settings app's memory page says what it is.

### Windows
- An app keeps its size to the eye when its window moves between monitors of different
  scales, and shows its next frame at once after the move.
- With App scaling, a task takes the new monitor's density once the move ends, keeping the
  window's size.
- System (forced) scaling (`dsa app-window <package> --dpi-scaling system-forced`) gives
  the app the new monitor's density without relaunching it: its views are rebuilt at the new
  density and its state is kept. Its overlays are drawn at the density of the monitor they
  are on.
- An app opens on the monitor it was last closed on, at the size it opens with, and a window
  reopened on a lower-scale monitor comes back at the size it closed at.
- Android's display grows for the monitors connected when a window opens, so a maximized
  window on a large secondary monitor is drawn whole. Any strip the app cannot cover is
  filled with the app's colour.
- A left or top edge drag keeps the opposite edge in place, and a window keeps the size it
  was let go at.
- Snap Layouts open when the pointer rests on the maximize button, also on a restored
  window, and a snapped window keeps the place Windows gave it.
- The app name in the title bar is smooth at every monitor scale.
- While a maximized or restored window waits for the app's next frame, the frame it already
  has is shown unstretched at the window's top left and the rest is filled with the app's
  colour, so the picture no longer jumps to the middle, squeezes, or shows the desktop
  through the window.
- The window shown while Android starts plays a drawn boot animation in a 16:9 window, then
  fades into the app.
- App windows stay open and keep drawing text and images when DSA's window manager restarts.
- Android's own screens, such as the Android version logo, open in a window.

### Default apps and system screens
- Clock, Calculator, Gallery, Camera, Music, Recorder and Files ship with DSA's design.
- Android's Settings, permission dialogs, package installer and share sheet follow DSA's
  design: cards, large titles and a full Material 3 colour scheme from DSA's blue.
- System Tracing in developer options and the Android version easter egg are back.

### Graphics, video and camera
- Video no longer flickers green (YouTube Shorts, Spotify Canvas), a decoder that runs out
  of buffers recovers, and host decoding has low latency, so videos that stayed black or
  stalled play.
- More graphics memory is shared with Android by default, so a large window needs no extra
  copy.
- The Camera app shows its preview, a photo of another shape than the preview is cropped at
  the centre instead of stretched, and Windows' camera light goes off as soon as the app
  lets the camera go.
- Fixed a YouTube crash in the Vulkan driver.

### Clipboard, widgets and games
- Images copied on either side can be pasted on the other.
- The widget picker groups widgets by app and shows previews.
- A new Games page in the settings app: with Keep game focus on, a game keeps running when
  another Android app's window takes the focus.

### Google Play and stores
- Apps from Google Play get images made for a phone's density, so they look sharp.
- Every app sees the memory the VM may grow to, so apps that refused to run on a small
  device now run, and Google Play sees the PC's installed memory.
- The settings app shows the Google device ID again, and says why when it is missing.
- Alternative stores: ONE store, Aurora Store and F-Droid install from the settings app
  (Advanced, Google Play) or with `dsa stores install onestore|aurora|fdroid`.

### ARM apps
- Google's ARM translator works again: its API 37 packages left out the library its
  translated code runs in, so ARM apps aborted at launch. If you fetched Google's translator
  before, run `dsa arm-translation fetch google` again.
- The notice about a 32-bit app shows every time such an app fails, and says what to
  install.

### Settings and command line
- The Start button becomes Restart while Android runs, and `dsa android restart --wait`
  restarts a running Android and returns once it runs again.
- When the hypervisor is not running because of a setting Windows can change (Virtual
  Machine Platform or the hypervisor launch type), the settings app and setup offer to fix
  it and restart.
- Installers ship per Android version: the default installer, and installers that stay on
  Android 17 or Android 16.
- The APK installer's window is only as tall as what it shows.
- Version numbers name the channel: a stable release is `X.Y.0`, a pre-release has a patch
  number above 0.

### Linux and macOS
- macOS: the arm64 guest boots on Apple's Virtualization framework, the installer and disk
  image carry DSA's design, opening DSA starts the settings app, macOS names DSA's background
  items DSA, task windows share the Windows window rules, and opening an app starts a
  stopped Android.
- Linux: the window shown while Android starts is named for screen readers and fades into
  the app's first frame.
- Both hosts are still in development and not released.

### Fixes
- Fixed what kept Android from starting on Windows 10 (reported on Windows 10 LTSC 21H2), and
  a failure of the host no longer marks an Android image as failed. An image marked failed
  before is tried again, and the reason is shown.
- Right after DSA is updated, apps opened from the Start menu run the updated window program
  from their first launch, even before Android has started.
- DSA never stops an app that is still in use, and a task stays its app's when a permission
  dialog becomes its first screen.
- A still app's window shows its content again after DSA's agent in Android restarts,
  instead of the starting screen.
- A stopped Android stays stopped when File Explorer looks at Android's files.
- Screen reader focus reaches Windows at once.
- The settings app no longer hangs the desktop while its memory page is open with an
  accessibility tool running.
- DSA's agent in Android no longer freezes when an app closes while the agent asks it about
  an accessibility event.

## v1.0.0 (2026-11-16)

The first stable release of Desktop Subsystem for Android™ (DSA) on Windows 11, x64 and ARM64.

### Android in its own VM
- Android 16 and 17 run in a dedicated lightweight VM created through the Host Compute
  Service, with DSA's own kernel (binder built in). The user's WSL is never touched.
- Idle memory goes back to Windows: Android dozes when no window is open, free pages are
  reported to the host, and closed apps' memory is reclaimed.
- Signed Android image and DSA updates; DSA updates have a stable and a pre-release channel.

### One window per Android task
- Every Android task is a native window with its own taskbar entry, icon and title bar,
  snap layouts, Alt+Tab and per-monitor density.
- App overlays, toasts and picture-in-picture appear as their own windows.
- Host text input through the Windows input method (TSF), with Korean composition inline.

### Graphics
- OpenGL ES through ANGLE and Vulkan remoted to the host GPU (gfxstream), with shared memory
  for host-visible buffers and video, GPU reset recovery, and a Dozen fallback for GPUs
  without native Vulkan.

### Desktop integration
- Start menu entries, notifications in the Windows notification center, drag and drop of
  files, an APK installer, desktop widgets, networking with the host's DNS.
- Optional ARM translation and an optional Google Play installer; DSA ships neither Google
  software nor a store.

### Settings and command line
- The DSA settings app in 14 languages, and the `dsa` command for everything it does.

### Not yet released
- Linux and macOS hosts are in development.

Android is a trademark of Google LLC.
