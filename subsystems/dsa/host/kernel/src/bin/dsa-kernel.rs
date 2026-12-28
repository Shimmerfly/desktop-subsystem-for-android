//! Android's kernel as a program of this computer: it enters the kernel's image and runs each of
//! Android's processes as `dsa-process`.

fn main() {
    let program = dsx_process::programs::Kernel {
        name: "dsa-kernel",
        // The release this program belongs to, which the installer build sets.
        version: option_env!("DSA_VERSION").unwrap_or(env!("CARGO_PKG_VERSION")),
        guest_program: "dsa-process",
    };
    // Has the image say each step of Android's start in the kernel's messages (dsa-trace.rc), and the
    // kernel whom the threads waited for that the start goes through (hosted/kernel/waits.c). It also says
    // which processor an expedited grace period of RCU's waits for, once that takes 200 ms: 12 of 78 starts
    // on a PC stood for 1.3 to 3.1 s in one, and Linux says so only after 21 s.
    let test_words = concat!(
        "androidboot.hardware.dsa_boot_trace=1",
        " hosted_waits.of=app_process64,main,zygote64,system_server",
        " rcupdate.rcu_exp_cpu_stall_timeout=200",
    );
    dsx_process::programs::kernel_with(&program, test_words)
}
