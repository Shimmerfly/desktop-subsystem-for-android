//! While task windows are shown, the window manager gives memory back only when something lets
//! memory go: it once did so every five minutes as well, which woke it while nothing changed and
//! gave back pages the windows' next frames touched again. What lets memory go on the GPU (a
//! task window's frame texture, its swapchains, a swapchain made smaller) says so through the
//! window manager's devices, which ring the trim. These tests check that each of those rings
//! once, and that nothing rings while the textures and swapchains stay as they are.
#![cfg(windows)]

use std::sync::Arc;
use std::time::Instant;

use dsa_host_core::compositor::surface_calls::{
    SURFACE_OP_FILL, SURFACE_OP_RELEASE_ALL, SURFACE_OP_RELEASE_SPLASH, SURFACE_OP_SPLASH,
    SURFACE_OP_TICK,
};
use dsa_host_core::queue::Bell;
use dsa_host_windows::compositor::present::Gpu;
use dsa_host_windows::compositor::surfaces::WindowSurfaces;
use dsa_protocol::window_host::types::SurfaceCall;

/// Whether `bell` rang since `seen`, without waiting.
fn rang(bell: &Bell, seen: &mut u64) -> bool {
    let before = *seen;
    bell.wait_until(seen, Some(Instant::now()));
    *seen != before
}

/// Whether `gpu` heard that something let memory go, and whether that rang `bell`, since the
/// last look; both must agree.
fn let_go(gpu: &Gpu, bell: &Bell, seen: &mut u64) -> bool {
    let heard = gpu.take_let_go();
    assert_eq!(
        rang(bell, seen),
        heard,
        "the bell rings when, and only when, it is told"
    );
    heard
}

/// Carries out `op` on `surfaces` for a window of `size`, and fails on an error.
fn call(surfaces: &mut WindowSurfaces, op: u32, size: (u32, u32)) {
    let place = |_handle: isize| -> Option<u64> { Some(0) };
    let call = SurfaceCall {
        task_id: 1,
        call_id: 1,
        op,
        width: size.0,
        height: size.1,
        colour: 0x20_40_60,
        dpi: 96,
        ..Default::default()
    };
    for answer in surfaces.call(&call, None, &place) {
        assert!(answer.error.is_empty(), "op {op}: {}", answer.error);
    }
}

#[test]
fn nfr3_task_window_surfaces_tell_the_trim_once_when_they_let_memory_go_and_never_otherwise() {
    let gpu = match Gpu::new(None) {
        Ok(gpu) => gpu,
        Err(why) => {
            eprintln!("skipping: no Direct3D 11 device here ({why})");
            return;
        }
    };
    let bell = Bell::new();
    gpu.ring_on_let_go(&bell);
    let mut seen = 0;

    // A frame texture and a window's swapchains made, used and kept: nothing let go.
    let texture = gpu.shared_texture(64, 64).expect("a frame texture");
    let mut surfaces = WindowSurfaces::new(1, Arc::clone(&gpu), None).expect("the surfaces");
    call(&mut surfaces, SURFACE_OP_FILL, (1, 1));
    call(&mut surfaces, SURFACE_OP_SPLASH, (200, 100));
    for _ in 0..10 {
        call(&mut surfaces, SURFACE_OP_TICK, (0, 0));
        call(&mut surfaces, SURFACE_OP_FILL, (1, 1));
        call(&mut surfaces, SURFACE_OP_SPLASH, (200, 100));
    }
    assert!(!let_go(&gpu, &bell, &mut seen), "nothing went");

    // A swapchain made larger lets nothing go; one made smaller does, once.
    call(&mut surfaces, SURFACE_OP_SPLASH, (400, 200));
    assert!(!let_go(&gpu, &bell, &mut seen), "a larger splash");
    call(&mut surfaces, SURFACE_OP_SPLASH, (100, 50));
    assert!(let_go(&gpu, &bell, &mut seen), "a smaller splash");
    assert!(!let_go(&gpu, &bell, &mut seen), "once only");

    // The splash goes once the first frame is shown: once; asked again, nothing is left.
    call(&mut surfaces, SURFACE_OP_RELEASE_SPLASH, (0, 0));
    assert!(let_go(&gpu, &bell, &mut seen), "the splash went");
    call(&mut surfaces, SURFACE_OP_RELEASE_SPLASH, (0, 0));
    assert!(!let_go(&gpu, &bell, &mut seen), "no splash left to go");

    // The window closes: its swapchains go, once, however many let go together.
    call(&mut surfaces, SURFACE_OP_SPLASH, (200, 100));
    call(&mut surfaces, SURFACE_OP_RELEASE_ALL, (0, 0));
    assert!(
        let_go(&gpu, &bell, &mut seen),
        "the window's swapchains went"
    );
    drop(surfaces);
    assert!(!let_go(&gpu, &bell, &mut seen), "nothing was left to go");

    // A window program whose connection ends without a release lets them go when they drop.
    let mut surfaces = WindowSurfaces::new(1, Arc::clone(&gpu), None).expect("the surfaces");
    call(&mut surfaces, SURFACE_OP_FILL, (1, 1));
    assert!(!let_go(&gpu, &bell, &mut seen));
    drop(surfaces);
    assert!(
        let_go(&gpu, &bell, &mut seen),
        "the dropped window's swapchains went"
    );

    // The frame texture goes with its window: once.
    drop(texture);
    assert!(let_go(&gpu, &bell, &mut seen), "the frame texture went");
    assert!(!let_go(&gpu, &bell, &mut seen), "once only");
}
