//! What a Direct3D 11 device costs the process that has it on this Windows computer, for the ways to make
//! one that the window manager could use. Run it in release mode:
//!
//!   cargo run --release -p dsx-window --example device_memory
//!
//! The window manager has one device, on which it makes the textures that the renderer copies the frames of
//! the task windows into, and copies them on to the windows. Each way is tried in a process of its own, a few
//! times in turn: the driver's library, the device, three textures the size of windows with some hundred copies
//! between them, and the device let go of again. Each number is the process's private commit in MiB after
//! that, with its private memory in RAM behind the slash. The last columns are the threads there were with the
//! device, how long it took to make it, and how long a copy took, with the wait for the GPU.

#[cfg(not(windows))]
fn main() {
    eprintln!("this measures a Direct3D device on Windows");
}

#[cfg(windows)]
fn main() {
    windows_only::main()
}

#[cfg(windows)]
mod windows_only {
    use std::process::Command;
    use std::time::{Duration, Instant};
    use windows::core::{Interface, Result};
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::{
        D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL,
        D3D_FEATURE_LEVEL_10_0,
    };
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Query, ID3D11Texture2D,
        D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_CREATE_DEVICE_FLAG, D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS,
        D3D11_QUERY_DESC, D3D11_QUERY_EVENT, D3D11_RESOURCE_MISC_SHARED,
        D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_DEFAULT,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::IDXGIDevice3;
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    const TIMES: usize = 3;
    const COPIES: usize = 300;
    /// The name of each way, its driver, its flags beside those the window manager asks for, and the highest
    /// features it asks for.
    const WAYS: [(
        &str,
        D3D_DRIVER_TYPE,
        D3D11_CREATE_DEVICE_FLAG,
        Option<D3D_FEATURE_LEVEL>,
    ); 5] = [
        (
            "as now",
            D3D_DRIVER_TYPE_HARDWARE,
            D3D11_CREATE_DEVICE_FLAG(0),
            None,
        ),
        (
            "no threads of the driver's",
            D3D_DRIVER_TYPE_HARDWARE,
            D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS,
            None,
        ),
        (
            "features 10.0",
            D3D_DRIVER_TYPE_HARDWARE,
            D3D11_CREATE_DEVICE_FLAG(0),
            Some(D3D_FEATURE_LEVEL_10_0),
        ),
        (
            "both",
            D3D_DRIVER_TYPE_HARDWARE,
            D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS,
            Some(D3D_FEATURE_LEVEL_10_0),
        ),
        (
            "drawn by the processor",
            D3D_DRIVER_TYPE_WARP,
            D3D11_CREATE_DEVICE_FLAG(0),
            None,
        ),
    ];

    pub fn main() {
        if let Some(way) = std::env::args().nth(1) {
            let way = way.parse::<usize>().expect("which way");
            return match one(way) {
                Ok(line) => println!("{line}"),
                Err(why) => println!("{:28} {why}", WAYS[way].0),
            };
        }
        println!(
            "{:28} {:>11} {:>11} {:>11} {:>11} {:>7} {:>8} {:>8}",
            "MiB: commit / in RAM",
            "before",
            "device",
            "copies",
            "let go",
            "threads",
            "make ms",
            "copy us"
        );
        let me = std::env::current_exe().expect("this program");
        for _ in 0..TIMES {
            for (way, (name, ..)) in WAYS.iter().enumerate() {
                let told = Command::new(&me).arg(way.to_string()).output();
                let told = told.expect("this program starts");
                print!("{}", String::from_utf8_lossy(&told.stdout));
                if !told.status.success() {
                    println!("{name:28} ended with {}", told.status);
                }
            }
        }
    }

    fn one(way: usize) -> Result<String> {
        let (name, driver, flags, features) = WAYS[way];
        let before = memory();
        let began = Instant::now();
        let (device, context) = make(driver, flags, features)?;
        let took = began.elapsed();
        settle();
        let with_device = memory();
        let textures = (0..3)
            .map(|_| texture(&device, 1280, 1792))
            .collect::<Result<Vec<_>>>()?;
        let began = Instant::now();
        for copy in 0..COPIES {
            // SAFETY: both textures are of this device and of one size.
            unsafe {
                context.CopyResource(&textures[(copy + 1) % 3], &textures[copy % 3]);
                context.Flush();
            }
            finish(&device, &context)?;
        }
        let copied = began.elapsed() / COPIES as u32;
        settle();
        let (with_copies, threads) = (memory(), threads());
        drop(textures);
        // SAFETY: plain calls of a live device and its context.
        unsafe {
            context.ClearState();
            context.Flush();
            device.cast::<IDXGIDevice3>()?.Trim();
        }
        drop((context, device));
        settle();
        let shown = |(commit, private): (u64, u64)| {
            format!("{:.1}/{:.1}", commit as f64 / MIB, private as f64 / MIB)
        };
        Ok(format!(
            "{name:28} {:>11} {:>11} {:>11} {:>11} {threads:>7} {:>8.1} {:>8.0}",
            shown(before),
            shown(with_device),
            shown(with_copies),
            shown(memory()),
            took.as_secs_f64() * 1e3,
            copied.as_secs_f64() * 1e6,
        ))
    }

    fn make(
        driver: D3D_DRIVER_TYPE,
        flags: D3D11_CREATE_DEVICE_FLAG,
        features: Option<D3D_FEATURE_LEVEL>,
    ) -> Result<(ID3D11Device, ID3D11DeviceContext)> {
        let (mut device, mut context) = (None, None);
        // SAFETY: every out pointer is a local.
        unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | flags,
                features.as_ref().map(std::slice::from_ref),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
        }
        Ok((device.expect("a device"), context.expect("its context")))
    }

    /// A texture as a task window's frames arrive in.
    fn texture(device: &ID3D11Device, width: u32, height: u32) -> Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0)
                as u32,
            ..Default::default()
        };
        let mut texture = None;
        // SAFETY: the description lives across the call, and the out pointer is a local.
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture))? };
        Ok(texture.expect("a texture"))
    }

    /// Returns once the GPU did what the context was given.
    fn finish(device: &ID3D11Device, context: &ID3D11DeviceContext) -> Result<()> {
        let asks = D3D11_QUERY_DESC {
            Query: D3D11_QUERY_EVENT,
            ..Default::default()
        };
        let mut query: Option<ID3D11Query> = None;
        // SAFETY: the description lives across the call, and the out pointer is a local.
        unsafe { device.CreateQuery(&asks, Some(&mut query))? };
        let query = query.expect("a query");
        // SAFETY: plain calls of a live context with a query of its device. No data is asked for: it
        // says with its code whether the GPU is there yet.
        unsafe {
            context.End(&query);
            while (Interface::vtable(context).GetData)(
                Interface::as_raw(context),
                Interface::as_raw(&query),
                std::ptr::null_mut(),
                0,
                0,
            )
            .0 == 1
            {
                std::thread::yield_now();
            }
        }
        Ok(())
    }

    /// The driver's own threads do what they do after a device was made or let go of.
    fn settle() {
        std::thread::sleep(Duration::from_millis(700));
    }

    const MIB: f64 = (1 << 20) as f64;

    /// This process's private commit, and its private memory in RAM.
    fn memory() -> (u64, u64) {
        // SAFETY: zeros are a value of the counters, which the call fills, as long as it is told.
        unsafe {
            let mut told: PROCESS_MEMORY_COUNTERS_EX2 = std::mem::zeroed();
            told.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
            let at = (&raw mut told).cast::<PROCESS_MEMORY_COUNTERS>();
            assert_ne!(K32GetProcessMemoryInfo(GetCurrentProcess(), at, told.cb), 0);
            (told.PrivateUsage as u64, told.PrivateWorkingSetSize as u64)
        }
    }

    fn threads() -> usize {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
        };
        // SAFETY: the entry says how long it is, and the snapshot is closed once.
        unsafe {
            let all = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            assert_ne!(all, INVALID_HANDLE_VALUE);
            let mut one: THREADENTRY32 = std::mem::zeroed();
            one.dwSize = size_of::<THREADENTRY32>() as u32;
            let (mut count, mut more) = (0, Thread32First(all, &mut one));
            while more != 0 {
                count += usize::from(one.th32OwnerProcessID == std::process::id());
                more = Thread32Next(all, &mut one);
            }
            CloseHandle(all);
            count
        }
    }
}
