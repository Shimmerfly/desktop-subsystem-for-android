//! What the hypervisor keeps of this Windows computer's memory for a compartment's virtual processors, and
//! what of it is the host's again when those that nobody uses go. Run it where no other program makes
//! compartments or virtual machines meanwhile, in release mode:
//!
//!   cargo run --release -p dsx-syscall --example processors
//!
//! As many threads as the first column says run their code at once, so each has a processor. Then all but
//! one wait. The pages are the hypervisor's own count of all it was given by the host
//! (`\Hyper-V Hypervisor\Total Pages`), without those there were before the compartment: the host counts them
//! to no process. The last columns say how long the processors took to go, how long threads that run at
//! once took to have them again, and how long one took that finds a processor whose thread rests.

#[cfg(not(all(windows, target_arch = "x86_64")))]
fn main() {
    eprintln!("this measures a compartment of an x86-64 computer with Windows");
}

#[cfg(all(windows, target_arch = "x86_64"))]
fn main() {
    windows::main()
}

#[cfg(all(windows, target_arch = "x86_64"))]
mod windows {
    use dsx_syscall::x86_64::{Reg, Value};
    use dsx_syscall::{Access, Compartment, Exit, Pages, SyscallTrap, Thread};
    use std::process::Command;
    use std::sync::Barrier;
    use std::time::{Duration, Instant};

    const CODE_AT: u64 = 0x40_0000;
    /// dec rcx; jnz back to it; syscall
    const CODE: &[u8] = &[0x48, 0xFF, 0xC9, 0x75, 0xFB, 0x0F, 0x05];
    /// Long enough that all threads are in their code at once, some hundredths of a second.
    const TURNS: u64 = 100_000_000;

    pub fn main() {
        if !Compartment::available() {
            return eprintln!("this computer's hypervisor is off");
        }
        println!(
            "threads  pages: stands   all run  given up  rests | give up, ms  again, ms  one, us"
        );
        for threads in [1, 2, 4, 8, 16, 32, 64] {
            row(threads);
        }
    }

    fn row(count: usize) {
        let before = pages();
        let mut text = Pages::new(CODE.len());
        text.bytes_mut()[..CODE.len()].copy_from_slice(CODE);
        let compartment = Compartment::new(SyscallTrap::Target).expect("a compartment");
        let (at, len) = (text.bytes_mut().as_mut_ptr(), text.len());
        // SAFETY: the pages outlive the compartment's use of them.
        unsafe { compartment.attach(CODE_AT, at, len, Access::READ_EXECUTE) }.expect("its code");
        // A guest's thread stays on the host's that made it, so those go through the steps together.
        let (begins, ends) = (&Barrier::new(count + 1), &Barrier::new(count + 1));
        let compartment = &compartment;
        std::thread::scope(|scope| {
            for number in 0..count {
                scope.spawn(move || {
                    let mut thread = compartment.thread(CODE_AT, 0).expect("a thread");
                    for step in STEPS {
                        begins.wait();
                        match step {
                            Step::First if number == 0 => runs(&mut thread, 1),
                            Step::Last if number == count - 1 => runs(&mut thread, 1),
                            Step::All => runs(&mut thread, TURNS),
                            _ => {}
                        }
                        ends.wait();
                    }
                });
            }
            let step = || {
                begins.wait();
                let began = Instant::now();
                ends.wait();
                began.elapsed()
            };
            step();
            let stands = pages() - before;
            step();
            let made = compartment.processors();
            let all = pages() - before;

            let began = Instant::now();
            let gone = compartment.give_unused(Duration::ZERO, || true);
            let going = began.elapsed();
            let less = pages() - before;

            // One that finds the processor of another thread, which rested.
            std::thread::sleep(Duration::from_millis(5));
            let one = step();
            let anew = step();
            let again = anew.saturating_sub(step());
            let rested = compartment.rest(Duration::ZERO);
            let rests = pages() - before;
            println!(
                "{count:7} {stands:14} {all:9} {less:9} {rests:6} | {:11.2} {:10.2} {:8.0}  \
                 ({made} processors, {gone:?} went, rested {rested:?})",
                going.as_secs_f64() * 1e3,
                again.as_secs_f64() * 1e3,
                one.as_secs_f64() * 1e6,
            );
        });
    }

    /// Which threads run their code in a step.
    #[derive(Clone, Copy)]
    enum Step {
        First,
        Last,
        All,
    }
    /// The last two are the same but for the processors, which the second finds there.
    const STEPS: [Step; 5] = [Step::First, Step::All, Step::Last, Step::All, Step::All];

    /// Has the thread run its code until its call.
    fn runs(thread: &mut Thread<'_>, turns: u64) {
        let registers = [
            (Reg::Rip, Value::Word(CODE_AT)),
            (Reg::Rcx, Value::Word(turns)),
        ];
        thread.set(&registers).expect("its registers");
        assert_eq!(thread.run().expect("it runs"), Exit::Syscall);
    }

    /// How many pages the hypervisor has of the host, for everything it runs.
    fn pages() -> i64 {
        let told = Command::new("typeperf")
            .args(["-sc", "1", r"\Hyper-V Hypervisor\Total Pages"])
            .output()
            .expect("typeperf runs");
        // The line with the value is the time and the number, each between quotes.
        let told = String::from_utf8_lossy(&told.stdout).into_owned();
        let value = told.lines().filter(|line| line.starts_with('"')).nth(1);
        let value = value.and_then(|line| line.split('"').nth(3));
        value
            .and_then(|value| value.parse::<f64>().ok())
            .unwrap_or_else(|| panic!("typeperf said: {told}")) as i64
    }
}
