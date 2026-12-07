# guest/hwcomposer

`dsa-hwcomposer` is the guest's composer HAL (`android.hardware.graphics.composer3`,
version 4). SurfaceFlinger composes one freeform display through it, as on any device.
The host never receives that display. The hwcomposer cuts each frame into one frame per
task and sends each to its own host display, so each host window shows its own app and
nothing else.

## How a frame travels

1. The agent reports every task's ID and bounds (`TaskUpdated`, `TaskRemoved`) on the
   control channel. The hwcomposer subscribes to `dsa-channeld`'s binder service
   (`io.github.thisisthepy.dsa.channel.IChannel/default`) and keeps the latest bounds. It
   reaches the daemon with the client the guest's HALs share (`dsa/guest/channel_link/`):
   it subscribes each time the service manager reports the daemon's service registered, and
   never looks for the daemon on a timer.
2. At each `presentDisplay`, it splits the display's layers among the tasks
   (`src/task_layout.cpp`, rules below).
3. Each task gets a host display the first time it has a layer. The hwcomposer creates it
   with renderControl (`rcCreateDisplayById`), sized to the task's bounds, and sends
   `TaskFrames {task_id, display_id}` before the first frame. A task keeps its display until
   `TaskRemoved`, when the display and its ColorBuffers are released.
4. The task's layers are composed on the host GPU with `rcComposeWithoutPost`
   (`ComposeDevice_v2`) into the top-left corner of a ColorBuffer. Layer frames are moved
   so the task's top left corner is the origin. The ColorBuffers are made at the display's
   size, the largest a task can be, so resizing a window remakes none of them; only the
   task display's size (`rcSetDisplayPose`) follows the task, and it tells the host how
   much of the ColorBuffer the frame fills. The request names display 0, not
   the task's: given a display, the host would make the target that display's frame
   before composing into it, and the window would show each frame one late. Once the
   compose has finished, the hwcomposer makes the ColorBuffer the task display's current
   one (`rcSetDisplayColorBuffer`), which is when the host copies it into the window. Two
   ColorBuffers per task alternate, so the host can show one while the next is composed.
   A task that has had no layer for 2 s (its window minimized, its app in the background)
   lets go of both, since its window shows its own copy of the last frame; the next frame
   makes them again. The hwcomposer asks SurfaceFlinger for a frame when they are due, as
   nothing else changes on the display then.

`presentDisplay` does not wait for the host. It hands the frame to a thread of its own,
which composes and posts it, and waits only until the frame before has gone out. That is
enough without release fences: SurfaceFlinger gives a buffer back to its app when the
present after the one that showed it returns, and by then the host has finished with it.
SurfaceFlinger latches and composes the next frame while the host composes this one,
instead of spending every round trip to the host on its main thread, where a late answer
held back the release of every app's buffers. The hwcomposer hands back no release fences
and declares `PRESENT_FENCE_IS_NOT_RELIABLE`.

## Which layers belong to which task

A layer belongs to the task whose bounds contain its display frame, clipped to the
display. When several tasks contain it (one window over another), the layer goes to:

1. the task whose bounds equal the frame exactly, if only one does (the task's own surface);
2. otherwise the task of the nearest layer below it that one of those tasks owns, since a
   task's layers are adjacent in z order;
3. otherwise the smallest of those tasks, then the lowest task ID.

Task bounds never overlap in practice: Android's freeform launch puts every new task at
the same place, and two tasks at the same place cannot be told apart, so the agent moves
tasks apart and reports the bounds a task is moving to. A task that moves keeps its host
display; a new size resizes it. Until the task's surface reaches its new place, no task
contains it and it is not sent.

After a task's size changes, its app still has its old surface until it draws again. A
frame composed at the new size then would show the old picture in a corner and nothing
beside it, while the host is already stretching the last frame over the resized window.
So the hwcomposer holds a resized task's frames until one of the task's drawn layers fills
its new bounds (`ResizeGate` in `src/task_layout.cpp`), and only then resizes the task's
host display and sends the frame. An old surface that SurfaceFlinger clipped to a task that
shrank fills the bounds too, but shows part of a larger buffer, and does not count.

Only what was filling is held. If the last frame sent filled the task, the window keeps it,
stretched, with no time limit while the app has not responded, and an app silent for 2 s at one
size is logged once. Once the app has changed its drawn layers and they have been stable for
500 ms, the frame goes even if it does not fill the task, because that is the app's layout at
this size (a dialog, margins, letterboxing). If the last frame sent did not fill the task, nothing
is held, so such a window keeps updating. The same rule covers a frame of unchanged size, such as
an app's incomplete frame while it is recreated. A task's first frame goes as it is. The
hwcomposer asks SurfaceFlinger for a frame when a layout settles or a slow app is due to be
logged, in case nothing else changes.

When the agent restarts, it reports every task again and the host reopens their windows,
which have no frame yet. SurfaceFlinger presents only when something changes, so a still app
would leave its window on the host's splash. So the host asks for the frame of each window it
opens without one (`RequestTaskFrame`), once, and again after a second while none arrives, at
most three times. The hwcomposer posts the last frame it composed for the task to the task's
host display again at once (`lastPostedTarget`), and asks SurfaceFlinger for a new one. A
report with the bounds the task had (a new title, the focus) asks for no frame
(`reportAsksForFrame`), so it costs no frame of the whole display.

A layer no task contains is never sent: the wallpaper, display-wide backgrounds and dim
layers, and anything that straddles a window's edge. Sending it would put pixels that
belong to no window, or to another one, into a host window. A popup that reaches outside
its window is left out for the same reason.

## App overlay windows

An app overlay window (a window an app adds over other apps with the "display over other
apps" permission: floating lyrics, a chat head) is in no task. The agent reports each one as
it reports a task, in a `TaskUpdated` with `overlay` set, with the frame of the overlay's
surface as its bounds and an ID from 0x40000000 up, which no task has. The hwcomposer gives
it a host display of its own and announces it with `TaskFrames`, and the host shows it in a
borderless window that floats above the others.

- An overlay's layers are found before the tasks' (`assignLayersToTasks`), because an overlay
  floats over the tasks and would otherwise be drawn into the window of the task under it.
  The layers whose frame is exactly the overlay's are its surface. A layer above that surface
  and inside it is the overlay's too. A task's layer under the overlay stays the task's.
- While its app moves it, the agent's report is a frame behind: the overlay then takes the
  layer of its own size nearest to where it was, which is no task's and no other overlay's
  surface, and is composed from where that layer is.
- The host composes into a target it first clears to opaque black, which would put a black
  box around floating lyrics. So an overlay of one 8-bit RGBA layer that shows the whole of a
  buffer of its own size, unscaled, unturned and at full alpha, is not composed: the app's own
  buffer, which still has the transparency the app drew, is posted as the overlay's frame
  (`showsOwnBuffer`). Any other overlay is composed and is opaque where nothing is drawn; the
  log says which way each overlay goes.
- An overlay that covers the whole display (a screen filter, a dimmer) gets no frames of its
  own, so the host can open no window for it: that window would cover the user's desktop. Its
  layers, the topmost display-wide ones above every layer of an app task, at most one for each
  such overlay, are composed over every app task's frame instead (`Layout::screen`), as it
  covers every app on a phone's screen.

SurfaceFlinger composes some layers itself (client composition). For a task with such
layers, the part of the client target their frames cover is composed where the task's
lowest client layer sits.

## What the host does with it

- `TaskFrames {task_id, display_id}` tells the host that `display_id` carries the task's
  frames. Display IDs start at 1 (display 0 is the host renderer's own) and are reused
  after a task ends.
- Each frame is an `rcSetDisplayColorBuffer(display_id, colorBuffer)` with a ColorBuffer
  that is already composed. Its size is the task's bounds. The hwcomposer never sets a
  ColorBuffer on display 0.
- The hwcomposer sends `TaskFrames` again for every pairing whenever it subscribes to
  the channel anew, and after reconnecting to a restarted host renderer.

The emulator's host renderer allows eleven displays in all.
`dsa/graphics/patches/0005-*.patch` raises that to 64 for displays created by ID, which
gives 63 task windows; past that a task gets no frames and the hwcomposer logs it.

## Buffers shared between processes

An app's buffer has to reach the same host ColorBuffer in the app, in SurfaceFlinger and
in the hwcomposer. Without virtio-gpu, a gralloc buffer carries no host resource, so every
process derives the ColorBuffer handle from the buffer ID minigbm writes into the handle
(`dsa/graphics/include/dsa_shared_color_buffer.h`). The first process to use the buffer
creates the ColorBuffer with that handle; the others open it. The guest Vulkan driver does
the same (`dsa/graphics/patches/0002-*.patch`). Whoever creates it gives it the buffer's
own format, from the DRM format minigbm writes into the handle, through the same header:
the driver binds the buffer's VkImage, made in that format, to the ColorBuffer's memory. The hwcomposer closes its reference when
SurfaceFlinger can no longer show the buffer, and the host frees whatever a process still
holds when the process dies.

## Buffers a CPU writes

Without virtio-gpu, nothing moves what a CPU writes into a gralloc buffer to its host
ColorBuffer: a video decoder's pictures, a camera's frames and a layer an app draws in
software stayed in the guest's memory, and a video played its sound over a green picture.
So the hwcomposer copies them up (`src/cpu_upload.*`, with the rules in
`dsa/graphics/include/dsa_cpu_upload.h`):

- A buffer whose usage says a CPU writes it and the GPU does not draw it keeps its
  descriptors when SurfaceFlinger first sends it.
- At each validate, before SurfaceFlinger draws its client layers, each such layer's planes
  are read through a gralloc CPU lock and sent with `rcUpdateColorBuffer`. The lock needs the
  buffer imported from its handle (`AHardwareBuffer_createFromHandle`, cloning it, with the
  method number in `dsa/graphics/include/dsa_hardware_buffer_import.h`): a wrong method is
  refused before the mapper sees the buffer, and nothing is copied up. SurfaceFlinger's own
  graphics driver leaves these copies to the hwcomposer, so a failed copy shows a video as
  green. A failure is logged at its first, then once in 600 with its count. A layer whose
  buffer changed holds a new picture and is copied; a buffer seen again is copied only when
  a fingerprint of every eighth row of its planes changed. A buffer the GPU draws is never
  copied. The bytes copied each second (the planes' packed size, through the shared graphics
  memory or the stream) are logged at debug level.
- A YUV buffer whose planes hold no picture (a luma row of zeros over chroma rows of zeros,
  which no encoder makes and the host shows as solid green) is not copied up, and its layer
  keeps its last picture. Planes packed into the graphics memory the host shares are checked
  again once the host has read them: if they changed meanwhile, the ColorBuffer may hold
  something else, and the layer keeps its last picture too. The debug line counts both.
- A YUV buffer gets a YUV ColorBuffer from a host that lists
  `ANDROID_EMU_dsa_yuv_color_buffers` (`dsa/graphics/patches/0019-*.patch`), and its planes
  go up packed as the host's image lays them out. The host's compositor samples RGB images
  only, so a YUV layer is composed by SurfaceFlinger (`CLIENT`), from the same ColorBuffer.

The guest Vulkan driver does the same in the other processes that sample such a buffer, a
`PixelCopy` or a `TextureView` among them (`dsa/graphics/patches/guest/mesa/0008-*.patch`).

## Display

The display's size and density come from the kernel command line. `make-image.py` writes
these defaults into `image.json`, and the host replaces the width and height with a square as
long as the user's longest monitor, in guest pixels, when it starts the VM, and the density with the density of
a window on the user's main monitor (196 at a scale of 150%). SurfaceFlinger, and so every
app, starts at that same density (`androidboot.lcd_density`, which the host sets beside it):

| Property | Default |
|---|---|
| `androidboot.dsa.display_width` | 1920 |
| `androidboot.dsa.display_height` | 1080 |
| `androidboot.dsa.display_dpi` | 130 |
| `androidboot.dsa.display_refresh_rate` | 60 |

The display offers one configuration per refresh rate (60, 75, 90, 100, 120, 144, 165 and
240 Hz, `src/refresh_rates.h`), all the same size and in one group, so SurfaceFlinger moves
between them seamlessly. `display_refresh_rate` is only the rate it starts at. The host
chooses the rate while Android runs: the user's fastest monitor, at most 60 Hz while the
host's battery saver is on or while the user drags a window to a new size. It sends that rate to the agent (`DisplayRefresh`), which holds
the framework's refresh rate range at it, and SurfaceFlinger then sets the matching
configuration, whose period the vsync clock takes from its next tick.

The display can grow while Android runs. When a task's window opens and the monitors
connected then need a larger display, the host sends the size (`DisplaySize`). The hwcomposer
grows each side to it, never shrinks one, and takes no side past 16384 (`grownDisplaySize`).
It keeps the density and then reports the display connected again (`onHotplug`), which
SurfaceFlinger takes as a reconnection of the same display: it reads the configurations again
and remakes its display device at the new size, and the display manager and the window
manager follow. A hwcomposer that restarts starts at the boot size and is told the last size
again when it subscribes to the control daemon.

A window cannot be larger than this display. A task's ColorBuffers follow the task's own
size in steps (`taskBufferSize`), so a large display costs nothing per window. Only the client
target has the display's size, and only while SurfaceFlinger composes something itself (a
video's YUV pictures). Two seconds after the last such frame the hwcomposer lets go of the
client target's ColorBuffers and asks for a frame, on which SurfaceFlinger (with DSA's
framework patch, `dsa/guest/framework/patches/frameworks/native`) gives its own buffers back
too. The next frame that needs them allocates them again.

## Build and test

```
dsa/guest/hwcomposer/build.sh .scratch .scratch/build-hwcomposer
dsa/guest/hwcomposer/test.sh
```

`build.sh` fetches the pinned sources (`fetch.sh`): the frozen composer3 AIDL definitions
from `hardware/interfaces`, the binder NDK headers from `frameworks/native`, protobuf 3.21.12,
and the gfxstream guest tree with DSA's patches (through `dsa/graphics/fetch.sh`). It
generates the binder code with the Android SDK's `aidl` and builds with the NDK. The
binary links only `libc`, `libdl`, `liblog` and `libbinder_ndk`; C++ is linked in, because
the NDK's libc++ is not the platform's. `dsa/graphics/check-guest-driver.py --executable`
checks every import resolves against the image.

`test.sh` runs the task rules (`tests/task_layout_test.cpp`) and the channel messages
against the protocol vectors (`tests/channel_messages_test.cpp`), the present
pipeline (`tests/frame_pipeline_test.cpp`) and which layers are copied up and composed where
(`tests/cpu_upload_policy_test.cpp`) on the build machine. It
needs a C++17 compiler and protobuf-lite 3.21 (Debian: `libprotobuf-dev`).
`dsa/guest/channel_link/test.sh` tests how it reaches `dsa-channeld`, against fake daemons.

The composer is DSA's own code, written after ranchu's hwc3
(`device/generic/goldfish-opengl`, `system/hwc3`). Ranchu's builds only inside AOSP: it
needs libui, the HIDL composer resources and libdrm, none of which the NDK has, and its
composition paths (DRM, guest composition) do not apply to a VM without a display device.

## Files

| File | What it is |
|---|---|
| `src/task_layout.*` | The rules: which layer belongs to which task, task bounds, display pairings, holding a resized task's frames |
| `src/compose_request.*` | The `ComposeDevice_v2` request renderControl's `rcCompose` takes |
| `src/channel_messages.*` | `TaskUpdated`, `TaskRemoved` and `TaskFrames`, through the generated codec |
| `src/task_composer.*` | Per-task composition and posting, display lifetimes, shared ColorBuffers |
| `src/cpu_upload.*`, `src/cpu_upload_policy.*` | Copying what a CPU wrote into a layer's buffer up to the host, and which layers the host composes |
| `src/frame_pipeline.*` | The thread a frame goes to the host on, one frame in flight |
| `src/host_renderer.*`, `src/host_stream.*` | renderControl over vsock to the host renderer |
| `src/composer*.*`, `src/display.*`, `src/vsync_thread.*`, `src/main.cpp` | The composer HAL SurfaceFlinger talks to |
| `src/refresh_rates.*` | The display's refresh rates, one configuration each |
| `dsa-hwcomposer.rc`, `dsa-hwcomposer.xml` | Its init service and VINTF declaration, installed by `make-image.py` |
| `binder_ndk_platform_stub.c` | Link-time stand-ins for the platform's binder calls the NDK leaves out |
