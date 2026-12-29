//! Unmodified ARM64 code in a compartment: its system calls reach the host, it reaches no memory
//! but what is attached, and it sees the host's own processor.
//!
//! These need the computer's hypervisor, and on macOS a program signed with the entitlement to
//! use it. Where either is missing (the hosted CI runners have no hypervisor), each test says so
//! and passes without running.
#![cfg(all(target_arch = "aarch64", any(windows, target_os = "macos")))]

use dsx_syscall::aarch64::{self, Reg};
use dsx_syscall::{Access, Compartment, Exit, Pages, SyscallTrap};
use std::time::Duration;

const CODE_AT: u64 = 0x40_0000;
const DATA_AT: u64 = 0x60_0000;
const NOTHING_AT: u64 = 0x70_0000;

/// The hypervisor's turn, for one test at a time: a process holds one compartment at a time.
/// `None` where the hypervisor is not there for this program.
fn hypervisor() -> Option<std::sync::MutexGuard<'static, ()>> {
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    if Compartment::available() {
        return Some(
            ONE_AT_A_TIME
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        );
    }
    eprintln!("skipped: this computer's hypervisor is not there for this program");
    None
}

/// The bytes of these instructions.
fn code(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

/// A compartment with `words` at `CODE_AT` (read and execute) and one zeroed page at `DATA_AT`
/// attached as `data` says.
fn with_code(words: &[u32], data: Access) -> (Compartment, Pages, Pages) {
    let compartment = Compartment::new(SyscallTrap::Target)
        .unwrap_or_else(|error| panic!("a compartment: {error}"));
    let code = code(words);
    let mut text = Pages::new(code.len());
    text.bytes_mut()[..code.len()].copy_from_slice(&code);
    let mut page = Pages::new(1);
    // SAFETY: both allocations are returned with the compartment and outlive its use.
    unsafe {
        compartment
            .attach(
                CODE_AT,
                text.bytes_mut().as_mut_ptr(),
                text.len(),
                Access::READ_EXECUTE,
            )
            .expect("code attached");
        compartment
            .attach(DATA_AT, page.bytes_mut().as_mut_ptr(), page.len(), data)
            .expect("data attached");
    }
    (compartment, text, page)
}

const SVC: u32 = 0xD400_0001;
const RUN_FOR_EVER: u32 = 0x1400_0000;
/// `movz x<rd>, #imm`, and the same shifted by 16 bits.
const fn movz(rd: u32, imm: u32) -> u32 {
    0xD280_0000 | (imm << 5) | rd
}
const fn movz16(rd: u32, imm: u32) -> u32 {
    0xD2A0_0000 | (imm << 5) | rd
}
const GETPID: u32 = 172;
const EXIT: u32 = 93;

/// getpid, keep its result in x19, exit with it.
const TWO_CALLS: [u32; 6] = [
    movz(8, GETPID),
    SVC,
    0xAA00_03F3, // mov x19, x0
    movz(8, EXIT),
    SVC,
    RUN_FOR_EVER,
];

#[test]
fn fr48_a_syscall_of_unmodified_code_reaches_the_host() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) = with_code(&TWO_CALLS, Access::READ_WRITE);
    let mut thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");

    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    let call = thread.get(&aarch64::SYSCALL).unwrap();
    assert_eq!((call[0], call[7]), (u64::from(GETPID), CODE_AT + 8));

    // The host's answer goes back in x0, and the code carries on behind the instruction.
    thread.set(&[(Reg::X0, 1234)]).unwrap();
    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    assert_eq!(
        thread.get(&[Reg::X8, Reg::X19]).unwrap(),
        [u64::from(EXIT), 1234]
    );
}

#[test]
fn fr48_the_kernel_reads_and_gives_the_frame_of_the_code() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) = with_code(&TWO_CALLS, Access::READ_WRITE);
    let mut thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    assert_eq!(thread.run().unwrap(), Exit::Syscall);

    // The frame is the code's, behind the call, at EL0.
    let mut frame = thread.frame().unwrap();
    assert_eq!(frame[aarch64::FRAME_PC], CODE_AT + 8);
    assert_eq!(frame[aarch64::FRAME_SP], DATA_AT + 0x1000);
    assert_eq!(frame[aarch64::FRAME_PSTATE] & 0xF, 0);

    // A frame the kernel gives back runs from where it says, and never at EL1 or masked.
    frame[aarch64::FRAME_PC] = CODE_AT;
    frame[aarch64::FRAME_PSTATE] = aarch64::EL1_MASKED | 0x2000_0000;
    frame[19] = 7;
    thread.set_frame(&frame).unwrap();
    let given = thread.frame().unwrap();
    assert_eq!(given[aarch64::FRAME_PSTATE], 0x2000_0000);
    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    assert_eq!(
        thread.get(&[Reg::X8, Reg::X19]).unwrap(),
        [u64::from(GETPID), 7]
    );
}

#[test]
fn fr52_code_reads_no_memory_that_is_not_attached() {
    let Some(_turn) = hypervisor() else { return };
    let reads = [movz16(2, (NOTHING_AT >> 16) as u32), 0xF940_0041, SVC]; // ldr x1, [x2]
    let (compartment, _text, _page) = with_code(&reads, Access::READ_WRITE);
    let mut thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    assert_eq!(
        thread.run().unwrap(),
        Exit::Memory {
            address: NOTHING_AT,
            write: false,
            execute: false
        }
    );
    // The thread stands at the instruction, as its kernel finds it.
    assert_eq!(thread.frame().unwrap()[aarch64::FRAME_PC], CODE_AT + 4);
}

#[test]
fn fr52_code_writes_no_memory_attached_for_reading() {
    let Some(_turn) = hypervisor() else { return };
    let writes = [movz16(2, (DATA_AT >> 16) as u32), 0xF900_0041, SVC]; // str x1, [x2]
    let (compartment, _text, _page) = with_code(&writes, Access::READ);
    let mut thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    assert_eq!(
        thread.run().unwrap(),
        Exit::Memory {
            address: DATA_AT,
            write: true,
            execute: false
        }
    );
}

#[test]
fn fr52_code_does_not_run_memory_attached_as_data() {
    let Some(_turn) = hypervisor() else { return };
    let jumps = [movz16(2, (DATA_AT >> 16) as u32), 0xD61F_0040]; // br x2
    let (compartment, _text, _page) = with_code(&jumps, Access::READ_WRITE);
    let mut thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    assert_eq!(
        thread.run().unwrap(),
        Exit::Memory {
            address: DATA_AT,
            write: false,
            execute: true
        }
    );
}

#[test]
fn fr48_memory_detached_from_a_compartment_is_gone_for_its_code() {
    let Some(_turn) = hypervisor() else { return };
    let reads = [movz16(2, (DATA_AT >> 16) as u32), 0xF940_0041, SVC, SVC];
    let (compartment, _text, mut page) = with_code(&reads, Access::READ_WRITE);
    page.bytes_mut()[..8].copy_from_slice(&0x5A5A_u64.to_le_bytes());
    let mut thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    assert_eq!(thread.get(&[Reg::X1]).unwrap(), [0x5A5A]);

    compartment.detach(DATA_AT, page.len()).unwrap();
    let mut frame = thread.frame().unwrap();
    frame[aarch64::FRAME_PC] = CODE_AT;
    thread.set_frame(&frame).unwrap();
    assert_eq!(
        thread.run().unwrap(),
        Exit::Memory {
            address: DATA_AT,
            write: false,
            execute: false
        }
    );
}

#[test]
fn fr48_a_thread_whose_code_runs_stops_when_the_host_asks() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) = with_code(&[RUN_FOR_EVER], Access::READ_WRITE);
    let mut thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    let place = thread.place();
    let running = std::sync::Barrier::new(2);

    std::thread::scope(|scope| {
        scope.spawn(|| {
            running.wait();
            // The other host thread is in the compartment by now, or about to enter it:
            // both are covered.
            std::thread::sleep(Duration::from_millis(20));
            compartment.stop(place).unwrap();
        });
        running.wait();
        assert_eq!(thread.run().unwrap(), Exit::Stopped);
    });
    // The thread stands in its code, and runs on from there when it is run again.
    assert_eq!(thread.frame().unwrap()[aarch64::FRAME_PC], CODE_AT);
    compartment.stop(place).unwrap();
    assert_eq!(thread.run().unwrap(), Exit::Stopped);
}

#[test]
fn fr48_a_stop_asked_while_a_thread_is_outside_reaches_it_when_it_runs_next() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) = with_code(&TWO_CALLS, Access::READ_WRITE);
    let mut thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");

    // Asked twice before the thread runs: it is told once, before any of its code ran.
    compartment.stop(thread.place()).unwrap();
    compartment.stop(thread.place()).unwrap();
    assert_eq!(thread.run().unwrap(), Exit::Stopped);
    assert_eq!(thread.frame().unwrap()[aarch64::FRAME_PC], CODE_AT);
    assert_eq!(thread.run().unwrap(), Exit::Syscall);

    // And between two calls, with the call's result in its registers: it stands behind the
    // call, with the result.
    thread.set(&[(Reg::X0, 1234)]).unwrap();
    compartment.stop(thread.place()).unwrap();
    assert_eq!(thread.run().unwrap(), Exit::Stopped);
    let frame = thread.frame().unwrap();
    assert_eq!((frame[0], frame[aarch64::FRAME_PC]), (1234, CODE_AT + 8));
    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    assert_eq!(
        thread.get(&[Reg::X8, Reg::X19]).unwrap(),
        [u64::from(EXIT), 1234]
    );
}

#[test]
fn fr48_a_stop_that_meets_an_exception_on_its_way_out_follows_it() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) = with_code(&TWO_CALLS, Access::READ_WRITE);
    let mut thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    assert_eq!(thread.run().unwrap(), Exit::Syscall);

    // The processor took the call to EL1 and the stop takes the thread out before the vector's
    // first instruction ran. That moment cannot be met on purpose, so the thread is put there.
    thread
        .set(&[(Reg::Pc, aarch64::VECTORS + 8 * aarch64::ENTRY)])
        .unwrap();
    compartment.stop(thread.place()).unwrap();

    // The call is told first, and then the stop, with the thread behind the call.
    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    thread.set(&[(Reg::X0, 1234)]).unwrap();
    assert_eq!(thread.run().unwrap(), Exit::Stopped);
    let frame = thread.frame().unwrap();
    assert_eq!((frame[0], frame[aarch64::FRAME_PC]), (1234, CODE_AT + 8));
    assert_eq!(thread.run().unwrap(), Exit::Syscall);
}

#[test]
fn fr48_a_stop_is_for_one_thread_and_dies_with_it() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) = with_code(&TWO_CALLS, Access::READ_WRITE);
    let mut other = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    let ended = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    let place = ended.place();
    assert_ne!(place, other.place());

    compartment.stop(place).unwrap();
    drop(ended);
    let mut next = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    assert_eq!(next.place(), place);
    assert_eq!(next.run().unwrap(), Exit::Syscall);
    assert_eq!(other.run().unwrap(), Exit::Syscall);

    compartment.stop(Compartment::MAX_THREADS - 1).unwrap();
    compartment.stop(usize::MAX).unwrap();
}

#[test]
fn fr48_a_threads_vector_registers_are_read_and_written_from_outside() {
    let Some(_turn) = hypervisor() else { return };
    let vectors = [
        movz(0, 0x42),
        0x9E67_0001, // fmov d1, x0
        SVC,
        0x9E66_0020, // fmov x0, d1
        SVC,
    ];
    let (compartment, _text, _page) = with_code(&vectors, Access::READ_WRITE);
    let mut thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    let area = thread.extended().unwrap();
    // The records of a signal's frame: fpsimd_context first.
    assert_eq!(area[..4], aarch64::FPSIMD_MAGIC.to_le_bytes());
    let mut vectors = aarch64::Vectors::from_records(&area, sve_length(&area)).unwrap();
    assert_eq!(vectors.v[1][..8], 0x42_u64.to_le_bytes());

    vectors.v[1][..8].copy_from_slice(&0x99_u64.to_le_bytes());
    if let Some(sve) = &mut vectors.sve {
        // Z1's low bits are V1.
        let at = usize::from(sve.length);
        sve.registers[at..at + 8].copy_from_slice(&0x99_u64.to_le_bytes());
    }
    let area = vectors.records();
    assert!(thread.set_extended(&area).unwrap());
    assert!(!thread.set_extended(&area[..100]).unwrap());
    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    assert_eq!(thread.get(&[Reg::X0]).unwrap(), [0x99]);

    // A thread made where this one ran starts with clear vector registers.
    drop(thread);
    let fresh = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    let area = fresh.extended().unwrap();
    let length = sve_length(&area);
    assert_eq!(
        aarch64::Vectors::from_records(&area, length),
        Some(aarch64::Vectors::zero(length))
    );
}

/// The length of the SVE registers that an area of a thread's records says it has, if any.
fn sve_length(area: &[u8]) -> Option<u16> {
    let at = aarch64::FPSIMD_RECORD;
    let sve = area.get(at..at + 10)?;
    (sve[..4] == aarch64::SVE_MAGIC.to_le_bytes()).then(|| u16::from_le_bytes([sve[8], sve[9]]))
}

#[test]
fn fr48_a_breakpoint_is_told_with_its_syndrome() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) = with_code(&[0xD420_0000], Access::READ_WRITE); // brk #0
    let mut thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    let Exit::Fault { syndrome, .. } = thread.run().unwrap() else {
        panic!("a fault")
    };
    assert_eq!(aarch64::class(syndrome), aarch64::EC_BRK);
    // The thread stands at the instruction, as the processor leaves it.
    assert_eq!(thread.frame().unwrap()[aarch64::FRAME_PC], CODE_AT);
}

#[test]
fn fr48_a_hardware_breakpoint_the_kernel_sets_is_met() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) = with_code(&TWO_CALLS, Access::READ_WRITE);
    let mut thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    let control = 1 | (0b10 << 1) | (0b1111 << 5);
    assert!(
        !thread.set_debug(&[(CODE_AT + 8, 1)], &[]).unwrap(),
        "EL1's too"
    );
    assert!(thread.set_debug(&[(CODE_AT + 8, control)], &[]).unwrap());
    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    let Exit::Fault { syndrome, .. } = thread.run().unwrap() else {
        panic!("a fault")
    };
    assert_eq!(aarch64::class(syndrome), aarch64::EC_BREAKPOINT);
    assert_eq!(thread.frame().unwrap()[aarch64::FRAME_PC], CODE_AT + 8);
}

/// The value of a sysctl of the host's that is a number, or `None` where there is none.
#[cfg(target_os = "macos")]
fn sysctl(name: &str) -> Option<i64> {
    let name = std::ffi::CString::new(name).unwrap();
    let mut value: i64 = 0;
    let mut len = std::mem::size_of::<i64>();
    // SAFETY: an out pointer to a local of the length given.
    let found = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&raw mut value).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (found == 0).then_some(value)
}

#[cfg(target_os = "macos")]
#[test]
fn fr54_the_processor_the_code_sees_is_the_hosts() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) = with_code(&TWO_CALLS, Access::READ_WRITE);
    let thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    let identity = thread.identity().unwrap();
    let isar0 = identity[5];
    // Apple's own implementer code, as every Apple silicon processor has.
    assert_eq!(identity[0] >> 24, 0x61);
    // What the host's programs are told of the processor, the guest's kernel reads too.
    let features = [
        ("hw.optional.arm.FEAT_LSE", (isar0 >> 20) & 0xF >= 2),
        ("hw.optional.armv8_crc32", (isar0 >> 16) & 0xF >= 1),
        ("hw.optional.arm.FEAT_SHA256", (isar0 >> 12) & 0xF >= 1),
        ("hw.optional.arm.FEAT_AES", (isar0 >> 4) & 0xF >= 1),
    ];
    for (name, seen) in features {
        if let Some(host) = sysctl(name) {
            assert_eq!(host != 0, seen, "{name}");
        }
    }
}

/// The host's virtual counter, as its programs read it.
fn counter() -> u64 {
    let now: u64;
    // SAFETY: the instruction reads a counter that the host lets its programs read.
    unsafe { std::arch::asm!("isb", "mrs {now}, cntvct_el0", now = out(reg) now) };
    now
}

#[test]
fn fr54_the_counter_the_code_reads_is_the_hosts() {
    let Some(_turn) = hypervisor() else { return };
    let reads = [0xD53B_E040, SVC]; // mrs x0, cntvct_el0
    let (compartment, _text, _page) = with_code(&reads, Access::READ_WRITE);
    let mut thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    let before = counter();
    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    let after = counter();
    let seen = thread.get(&[Reg::X0]).unwrap()[0];
    assert!(
        (before..=after).contains(&seen),
        "{before} <= {seen} <= {after}"
    );
}

#[test]
fn fr48_threads_on_many_host_threads_run_at_once() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) = with_code(&TWO_CALLS, Access::READ_WRITE);
    std::thread::scope(|scope| {
        for answer in 0..16 {
            let compartment = &compartment;
            scope.spawn(move || {
                let mut thread = compartment
                    .thread(CODE_AT, DATA_AT + 0x1000)
                    .expect("a thread");
                assert_eq!(thread.run().unwrap(), Exit::Syscall);
                thread.set(&[(Reg::X0, answer)]).unwrap();
                assert_eq!(thread.run().unwrap(), Exit::Syscall);
                assert_eq!(
                    thread.get(&[Reg::X8, Reg::X19]).unwrap(),
                    [u64::from(EXIT), answer]
                );
            });
        }
    });
    // Each host thread's processor went with its last thread where a processor answers only
    // the host thread that made it.
    #[cfg(target_os = "macos")]
    assert_eq!(compartment.processors(), 0);
}

#[test]
fn nfr1_a_compartment_that_rests_goes_on_where_it_was() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) = with_code(&TWO_CALLS, Access::READ_WRITE);
    let mut thread = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    thread.set(&[(Reg::X0, 77)]).unwrap();

    // Used just now, so it does not rest for a long quiet; it does for none.
    assert!(!compartment.rest(Duration::from_secs(60)).unwrap());
    assert!(compartment.rest(Duration::ZERO).unwrap());
    assert!(compartment.rests());
    assert_eq!(compartment.processors(), 0);
    let takes = compartment.takes();
    assert_eq!((takes.waiting, takes.tables), (1, 0));
    assert!((1..1536).contains(&takes.registers), "{takes:?}");
    assert!((1..256).contains(&takes.folded), "{takes:?}");
    // What is attached meanwhile does not wake it, and it rests as before.
    let mut more = Pages::new(1);
    let (bytes, len) = (more.bytes_mut().as_mut_ptr(), more.len());
    // SAFETY: the pages live as long as the test, and are detached before.
    unsafe { compartment.attach(NOTHING_AT, bytes, len, Access::READ_WRITE) }.unwrap();
    compartment.detach(NOTHING_AT, len).unwrap();
    assert!(
        !compartment.rest(Duration::ZERO).unwrap(),
        "it rests already"
    );
    assert!(compartment.rests());

    // The thread runs on behind its call, with what the host gave it.
    assert_eq!(thread.run().unwrap(), Exit::Syscall);
    assert!(!compartment.rests());
    assert_eq!(
        thread.get(&[Reg::X8, Reg::X19]).unwrap(),
        [u64::from(EXIT), 77]
    );
}

/// Where any host thread may use a processor, those that nobody uses go while the compartment stands.
#[cfg(windows)]
#[test]
fn nfr1_processors_that_nobody_uses_go_and_come_again_while_others_work() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) = with_code(&TWO_CALLS, Access::READ_WRITE);
    let compartment = &compartment;
    let mut all_gone = 0;
    for round in 0..3 {
        let (ran, went) = (&std::sync::Barrier::new(9), &std::sync::Barrier::new(9));
        std::thread::scope(|scope| {
            for answer in 0..8 {
                scope.spawn(move || {
                    let mut thread = compartment
                        .thread(CODE_AT, DATA_AT + 0x1000)
                        .expect("a thread");
                    assert_eq!(thread.run().unwrap(), Exit::Syscall);
                    thread.set(&[(Reg::X0, answer)]).unwrap();
                    ran.wait();
                    went.wait();
                    assert_eq!(thread.run().unwrap(), Exit::Syscall);
                    let ends = thread.get(&[Reg::X8, Reg::X19]).unwrap();
                    assert_eq!(ends, [u64::from(EXIT), answer], "round {round}");
                });
            }
            ran.wait();
            let made = compartment.processors();
            let gone = compartment.give_unused(Duration::ZERO, || true);
            let left = compartment.processors();
            went.wait();
            assert_eq!((gone, left), (Ok(made - 1), 1));
            all_gone += made - 1;
        });
    }
    assert_ne!(all_gone, 0, "the threads always shared a processor");
}

/// Where a processor answers only the host thread that made it, each host thread gives its own
/// up.
#[cfg(target_os = "macos")]
#[test]
fn nfr1_a_compartment_rests_only_when_every_host_thread_gave_its_processor_up() {
    let Some(_turn) = hypervisor() else { return };
    let (compartment, _text, _page) = with_code(&TWO_CALLS, Access::READ_WRITE);
    let mut here = compartment
        .thread(CODE_AT, DATA_AT + 0x1000)
        .expect("a thread");
    assert_eq!(here.run().unwrap(), Exit::Syscall);
    let (ran, rest) = (std::sync::Barrier::new(2), std::sync::Barrier::new(2));
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut there = compartment
                .thread(CODE_AT, DATA_AT + 0x1000)
                .expect("a thread");
            assert_eq!(there.run().unwrap(), Exit::Syscall);
            ran.wait();
            rest.wait();
            // The last one to give its processor up has the compartment rest.
            assert!(compartment.rest(Duration::ZERO).unwrap());
            assert_eq!(there.run().unwrap(), Exit::Syscall);
        });
        ran.wait();
        // Another host thread still has its processor.
        assert!(!compartment.rest(Duration::ZERO).unwrap());
        assert_eq!(compartment.processors(), 1);
        rest.wait();
    });
    assert_eq!(here.run().unwrap(), Exit::Syscall);
}
