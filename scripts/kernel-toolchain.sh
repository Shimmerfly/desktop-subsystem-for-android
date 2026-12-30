#!/usr/bin/env bash
# The part of the kernel compile check that runs inside the build environment, the WSL
# distribution scripts/kernel-toolchain.ps1 makes. scripts/kernel-toolchain.ps1 and
# scripts/compile-check.ps1 pass it in on standard input, so the copy Windows checks out with
# CRLF line endings never has to run as it is.
#
#   setup <worktree> <bare clone>    install the tools, check out the pinned revision, configure
#                                    the kernel and generate its headers, for each processor;
#                                    nothing done twice
#   check <worktree> [--arch A] --all        compile every file of arch/hosted
#   check <worktree> [--options F] ...       with the options in the file F, for a worktree of another
#                                            repository that has the core and not dsa/kernel/hosted.config
#   check <worktree> [--arch A] <file>...    compile these files (paths under dsx/kernel/linux/)
#
# The kernel is built for the host's own processor, x86_64 or arm64, or for a browser, wasm, and
# the environment has a configuration of each, and one of the core's own test kernel (tests), for
# x86_64. --arch names one of them, or all (the default): a file is compiled for every one whose kernel
# builds it.
#
# <worktree> is the checkout's path as this distribution sees it (/mnt/d/...). Everything it
# makes stays in /root/dsx-kernel, on the distribution's own disk.
set -euo pipefail

home=/root/dsx-kernel
src="$home/src"
mirror="$home/linux"
# Android's own options, which the kernel DSA ships is built with. Without them a file that only
# such an option builds would never be compiled here.
options="$home/guest.config"
arches=(x86_64 tests arm64 wasm)
# `tests` is x86_64 with what the core's own test kernels are built with, all in one: the kernel's tests of itself
# are compiled there alone. It leaves out much of what Android's has, so the kernel's structures have other sizes.
test_options="$home/tests.config"
# The packages the "Core kernel test" workflow installs, with make and git, which its runner
# has already, and the ARM64 cross compiler and binutils. clang compiles for ARM64 itself; GNU's
# tools are there for what needs them.
packages=(clang lld llvm flex bison bc libelf-dev pahole erofs-utils cpio make git ca-certificates
    gcc-aarch64-linux-gnu binutils-aarch64-linux-gnu)
# Four cores, as every compile check on this machine. build.sh asks nproc, which reads this.
export OMP_NUM_THREADS=4

say() { echo "kernel-toolchain: $*" >&2; }

# WSL keeps the files that a build read in the PC's memory, and gives them back only when the distribution ends. So
# this shell and all it starts stay below 3 GiB with those files: the compilers need about 1 GiB.
group=/sys/fs/cgroup/kernel-toolchain
if ! { echo +memory > /sys/fs/cgroup/cgroup.subtree_control && mkdir -p "$group" && echo 3G > "$group/memory.high" &&
    echo $$ > "$group/cgroup.procs"; } 2> /dev/null; then
    say "the files that are read here may take much of the PC's memory: no limit could be set"
fi

# Where one processor's kernel is built, its compiler target, and the file that says what it
# was configured from. x86_64 keeps the names it had before there was a second processor.
out_of() { case "$1" in x86_64) echo "$home/out" ;; tests) echo "$home/out-tests" ;; arm64) echo "$home/out-arm64" ;; wasm) echo "$home/out-wasm" ;; esac; }
target_of_arch() { case "$1" in x86_64 | tests) echo x86_64-linux-gnu ;; arm64) echo aarch64-linux-gnu ;; wasm) echo wasm64-unknown-unknown ;; esac; }
configured_of() { case "$1" in x86_64) echo "$home/configured" ;; tests) echo "$home/configured-tests" ;; arm64) echo "$home/configured-arm64" ;; wasm) echo "$home/configured-wasm" ;; esac; }
options_of() { case "$1" in tests) echo "$test_options" ;; *) echo "$options" ;; esac; }
flags_of() {
    flags=(-C "$src" "O=$(out_of "$1")" ARCH=hosted LLVM=1 "CLANG_TARGET_FLAGS_hosted=$(target_of_arch "$1")" -j4)
    # LLVM's linker for WebAssembly is a program of its own.
    if [[ "$1" == wasm ]]; then flags+=(LD=wasm-ld); fi
}

revision_of() { grep -v '^#' "$1/dsx/kernel/linux/revision" | tr -d '[:space:]'; }

# Copies the worktree's dsx/kernel/linux into $mirror without carriage returns. A file whose
# content did not change keeps its time, so make compiles again only what changed.
sync_tree() {
    local from="$1/dsx/kernel/linux" to="$2" file rel
    mkdir -p "$to"
    tr -d '\r' <"${given_options:-$1/dsa/kernel/hosted.config}" >"$options"
    cat "$from/tests/init.config" "$from/tests/checks.config" "$from/tests/own-tests.config" | tr -d '\r' >"$test_options"
    while IFS= read -r -d '' file; do
        rel="${file#"$from"/}"
        mkdir -p "$(dirname "$to/$rel")"
        tr -d '\r' <"$file" >"$to/$rel.sync"
        if cmp -s "$to/$rel.sync" "$to/$rel"; then
            rm "$to/$rel.sync"
        else
            mv "$to/$rel.sync" "$to/$rel"
        fi
        # The Windows disk shows every file as executable, so only the scripts are made so.
        if [[ "$rel" == *.sh ]]; then chmod +x "$to/$rel"; fi
    done < <(find "$from" -type f -print0)
    # A file the worktree no longer has goes too.
    while IFS= read -r -d '' file; do
        rel="${file#"$to"/}"
        [[ -e "$from/$rel" ]] || rm "$file"
    done < <(find "$to" -type f -print0)
}

# arch/hosted of the kernel's tree follows the mirror the same way.
sync_arch() {
    local from="$mirror/arch/hosted" to="$src/arch/hosted" file rel
    while IFS= read -r -d '' file; do
        rel="${file#"$from"/}"
        if ! cmp -s "$file" "$to/$rel"; then
            mkdir -p "$(dirname "$to/$rel")"
            cp "$file" "$to/$rel"
        fi
    done < <(find "$from" -type f -print0)
    while IFS= read -r -d '' file; do
        rel="${file#"$to"/}"
        [[ -e "$from/$rel" ]] || rm "$file"
    done < <(find "$to" -type f -print0)
}

# What the configuration is made from: when it changes, the kernel is configured again.
config_key() {
    cat "$mirror/revision" "$mirror/arch/hosted/configs/"* "$(options_of "$1")" | sha256sum | cut -d' ' -f1
    # What only a browser's kernel has: its options and its patches.
    if [[ "$1" == wasm ]]; then
        find "$mirror/wasm" \( -name '*.config' -o -name '*.patch' \) -print0 | sort -z | xargs -0 cat | sha256sum | cut -d' ' -f1
    fi
    find "$mirror/arch/hosted" -name 'Kconfig*' -type f -print0 | sort -z | xargs -0 cat | sha256sum | cut -d' ' -f1
}

configured() { [[ "$(config_key "$1")" == "$(cat "$(configured_of "$1")" 2>/dev/null)" && -e "$(out_of "$1")/include/generated/autoconf.h" ]]; }

configure() {
    say "configuring the kernel for $1 and generating its headers (build.sh config, prepare)"
    local processor="$1"
    [[ "$1" != tests ]] || processor=x86_64
    DSX_KERNEL_ARCH="$processor" DSX_KERNEL_SRC="$src" DSX_KERNEL_OUT="$(out_of "$1")" \
        DSX_KERNEL_CONFIG="$(options_of "$1")" nice -n 19 "$mirror/build.sh" prepare
    config_key "$1" >"$(configured_of "$1")"
}

setup() {
    local worktree="$1" bare="$2" revision missing=() arch
    revision="$(revision_of "$worktree")"
    mkdir -p "$home"

    for package in "${packages[@]}"; do
        dpkg-query -W -f='${Status}' "$package" 2>/dev/null | grep -q 'ok installed' ||
            missing+=("$package")
    done
    if ((${#missing[@]})); then
        say "installing ${missing[*]}"
        export DEBIAN_FRONTEND=noninteractive
        apt-get update -q
        apt-get install -y -q "${missing[@]}"
        apt-get clean
    else
        say "the build tools are installed"
    fi

    if [[ "$(cat "$home/revision" 2>/dev/null)" != "$revision" || ! -e "$src/Makefile" ]]; then
        say "checking out $revision into $src"
        rm -rf "$src" "$home/revision"
        for arch in "${arches[@]}"; do rm -rf "$(out_of "$arch")" "$(configured_of "$arch")"; done
        mkdir -p "$src"
        # Git reads a pack on the Windows disk in small pieces, which takes many minutes
        # through WSL's file sharing. Copied whole, it takes seconds, and the copy becomes the
        # checkout's own repository.
        if [[ -e "$bare/HEAD" ]]; then
            cp -r "$bare" "$src/.git"
            git -C "$src" config core.bare false
        else
            git init -q "$src"
        fi
        if ! git -C "$src" cat-file -e "$revision^{commit}" 2>/dev/null; then
            say "the clone at $bare does not have $revision; fetching it from android.googlesource.com"
            git -C "$src" fetch -q --depth 1 https://android.googlesource.com/kernel/common "$revision"
        fi
        git -C "$src" checkout -q -f --detach "$revision"
        echo "$revision" >"$home/revision"
    else
        say "the kernel's source is at $revision"
    fi

    sync_tree "$worktree" "$mirror"
    for arch in "${arches[@]}"; do
        if configured "$arch"; then
            say "the kernel is configured for $arch and its headers are generated"
        else
            configure "$arch"
        fi
    done
    say "ready: $src, output in $(for arch in "${arches[@]}"; do printf '%s ' "$(out_of "$arch")"; done)"
}

# The make target that compiles one file of arch/hosted.
target_of() {
    case "$1" in
        */asm-offsets.c) echo "${1%.c}.s" ;;
        *.lds.S) echo "${1%.S}" ;;
        *.c | *.S) echo "${1%.*}.o" ;;
    esac
}

# Whether a kernel builds the files of `owner`: a browser's runs ARM64's programs, the test kernel x86_64's.
built_for() {
    local owner="$1" arch="$2"
    [[ "$owner" == all || "$owner" == "$arch" || ("$owner" == arm64 && "$arch" == wasm) || ("$owner" == x86_64 && "$arch" == tests) ]]
}

# Whether a file of arch/hosted is one kernel's own, and which: its name ends in _x86_64, _arm64 or
# _wasm. A file without any is built for all.
arch_of_file() {
    local base="${1##*/}"
    base="${base%.*}"
    case "$base" in
        *_x86_64) echo x86_64 ;;
        *_arm64) echo arm64 ;;
        *_wasm) echo wasm ;;
        *) echo all ;;
    esac
}

# The names that what was compiled for a browser asks for, and that only a file it leaves out defines:
# one of arch/hosted, or mm/vmalloc.c. Its link would stop at each. Whether the rest of the kernel has
# a name is seen only in a link: it takes every file of the kernel.
left_out_names() {
    local out wanted
    out="$(out_of wasm)"
    [[ -e "$out/arch/hosted/built-in.a" ]] || return 0
    wanted="$(mktemp)"
    # The archive names the objects of now. A folder may still hold one of a file that is left out.
    {
        llvm-nm --quiet -g -j "$out/arch/hosted/built-in.a" --defined-only | sed 's/^/has /'
        llvm-nm --quiet -g -j "$out/arch/hosted/built-in.a" --undefined-only | sed 's/^/asks /'
        find "$out" -name '*.o' ! -path "$out/arch/*" ! -path "$out/scripts/*" ! -name built-in.o -print0 |
            xargs -0 -r llvm-nm --quiet -g -j --defined-only | sed 's/^/has /'
        find "$out" -name '*.o' ! -path "$out/arch/*" ! -path "$out/scripts/*" ! -name built-in.o -print0 |
            xargs -0 -r llvm-nm --quiet -g -j --undefined-only | sed 's/^/asks /'
    } | awk '$1 == "has" { has[$2] = 1 } $1 == "asks" { asks[$2] = 1 }
        END { for (name in asks) if (!(name in has) && name !~ /^__real_/) print name }' >"$wanted"
    # A definition begins its line. One that ends there with a semicolon and has a bracket only declares.
    (cd "$src" && find arch/hosted -name '*.[cS]' ! -name '*.lds.S' ! -path '*/vdso/*' -print0 |
        xargs -0 awk '
            FILENAME == ARGV[1] { asked[$1] = 1; next }
            !/^[A-Za-z_]/ || /^(extern|EXPORT|DEFINE_)/ { next }
            /^SYM_[A-Z_]+\(/ { sub(/^SYM_[A-Z_]+\(/, "") }
            /\(.*;$/ && !/=/ { next }
            match($0, /[A-Za-z_][A-Za-z0-9_]*(\(|\)|\[| =|;)/) {
                name = substr($0, RSTART, RLENGTH)
                sub(/[^A-Za-z0-9_].*/, "", name)
                if (name in asked)
                    print FILENAME ": error: undefined symbol: " name ", which the kernel for a browser has only in this file, and it is left out there"
            }' "$wanted" mm/vmalloc.c) | sort -u
    rm -f "$wanted"
}

check() {
    local worktree="$1" all=0 wanted=all file targets own headers others status=0 log arch owner made linked
    local checked=()
    shift
    while (($#)); do
        case "$1" in
            --all) all=1; shift ;;
            --arch) wanted="$2"; shift 2 ;;
            --options) given_options="$2"; shift 2 ;;
            *) break ;;
        esac
    done
    case "$wanted" in
        all) checked=("${arches[@]}") ;;
        x86_64 | tests | arm64 | wasm) checked=("$wanted") ;;
        *) say "--arch is x86_64, tests, arm64, wasm or all, not $wanted"; return 2 ;;
    esac

    if [[ ! -e "$src/Makefile" ]]; then
        say "the build environment is not set up; run: pwsh scripts/kernel-toolchain.ps1"
        return 3
    fi
    if [[ "$(revision_of "$worktree")" != "$(cat "$home/revision")" ]]; then
        say "this worktree pins $(revision_of "$worktree"), the build environment has $(cat "$home/revision"); run: pwsh scripts/kernel-toolchain.ps1"
        return 3
    fi

    sync_tree "$worktree" "$mirror"
    sync_arch
    log="$(mktemp)"
    for arch in "${checked[@]}"; do
        # build.sh puts arch/hosted in afresh, so every object is compiled again afterwards.
        configured "$arch" || configure "$arch"
        flags_of "$arch"
        targets=()
        own=()
        others=()
        headers=0
        if ((all)); then
            targets=(arch/hosted/)
        else
            for file in "$@"; do
                owner="$(arch_of_file "$file")"
                built_for "$owner" "$arch" || continue
                case "$file" in
                    # Each test program is a program of the guest's, which the products' kernels check.
                    tests/*) [[ "$arch" != wasm && "$arch" != tests ]] || continue ;;&
                    arch/hosted/*.h) headers=1 ;;
                    arch/hosted/*.c | arch/hosted/*.S)
                        [[ -e "$mirror/$file" ]] && targets+=("$(target_of "$file")") ;;
                    tests/*.S)
                        # Each test program is one processor's: init.S is x86_64's.
                        [[ "$owner" == "$arch" || ("$owner" == all && "$arch" == x86_64) ]] &&
                            others+=("$file") ;;
                    # A program for both. A folder whose program includes a file that has to be made
                    # first has a prepare.sh, which makes it in the folder it is given.
                    tests/*.c)
                        others+=("$file") ;;
                esac
            done
            # A browser's kernel leaves out much of the others', by its options. The folder names what
            # it builds, and compiles again only what changed.
            if [[ "$arch" == wasm ]] && ((${#targets[@]})); then targets=(arch/hosted/); fi
            # A header is checked by compiling what includes it: every file of the architecture,
            # and files of the kernel's own that include the architecture's headers most.
            # The changed files are among the architecture's, and naming one beside it keeps make
            # from finishing a folder that was never built. They are named afterwards, on their own:
            # the folder leaves out a file whose option this configuration does not have.
            ((headers)) && { [[ "$arch" == wasm ]] || own=("${targets[@]}"); } && targets=(arch/hosted/ init/main.o kernel/sched/core.o mm/memory.o fs/namei.o fs/binfmt_elf.o \
                mm/huge_memory.o mm/khugepaged.o mm/pgtable-generic.o mm/pagewalk.o \
                kernel/events/hw_breakpoint.o fs/proc/task_mmu.o mm/mprotect.o mm/mremap.o \
                mm/migrate.o mm/rmap.o mm/madvise.o mm/gup.o mm/userfaultfd.o \
                kernel/time/vsyscall.o kernel/time/timekeeping.o kernel/time/namespace.o \
                lib/vdso/datastore.o)
            # And files of the kernel's own in which WebAssembly differs most: how functions are
            # called through pointers, what is written in assembler, and vmalloc's callers.
            [[ "$arch" == wasm ]] && ((headers)) && targets+=(kernel/bpf/core.o kernel/sys_ni.o \
                kernel/fork.o mm/util.o mm/slub.o mm/percpu.o fs/exec.o \
                net/socket.o lib/atomic64_test.o \
                lib/crypto/sha256.o kernel/trace/trace.o usr/initramfs_data.o)
        fi

        if ((${#targets[@]})); then
            say "compiling for $arch: ${targets[*]}"
            nice -n 19 make -k -s "${flags[@]}" "${targets[@]}" 2>&1 | sed "s#^#[$arch] #" | tee -a "$log" ||
                status=${PIPESTATUS[0]}
        fi
        if [[ "$arch" == wasm ]] && ((${#targets[@]})) && [[ -n "$(left_out_names | sed "s#^#[$arch] #" | tee -a "$log" /dev/stderr)" ]]; then
            status=1
        fi
        if ((${#own[@]})); then
            say "compiling for $arch: ${own[*]}"
            nice -n 19 make -k -s "${flags[@]}" "${own[@]}" 2>&1 | sed "s#^#[$arch] #" | tee -a "$log" ||
                status=${PIPESTATUS[0]}
        fi
        for file in "${others[@]}"; do
            say "compiling $file for $arch"
            own=()
            [[ "$file" == *.c ]] && own=(-O2 -ffreestanding -fno-stack-protector -Wall)
            # A program without a library is linked as well: only that shows a call to one.
            linked=(-c)
            if [[ "$file" == *.c ]] && grep -q '_start' "$mirror/$file"; then
                linked=(-nostdlib -static -fuse-ld=lld)
                [[ "$arch" != arm64 ]] || linked+=(-mno-outline-atomics)
            fi
            made=
            if [[ "$file" == *.c && -e "$mirror/${file%/*}/prepare.sh" ]]; then
                made="$(mktemp -d)"
                own+=("-I$made")
                if ! "$mirror/${file%/*}/prepare.sh" "$made"; then
                    echo "[$arch] $file: error: its prepare.sh failed" | tee -a "$log"
                    status=1
                fi
            fi
            nice -n 19 clang "--target=$(target_of_arch "$arch")" "${own[@]}" "${linked[@]}" -o /dev/null "$mirror/$file" 2>&1 |
                sed "s#^#[$arch] #" | tee -a "$log" || status=${PIPESTATUS[0]}
            [[ -z "$made" ]] || rm -rf "$made"
        done
        if ((${#targets[@]} + ${#others[@]} == 0)); then
            say "no kernel C, assembly or header file of $arch changed; nothing to compile for it"
        fi
    done

    if ((status)); then
        echo
        echo "The kernel's compile check failed. The errors:"
        grep -E "error:|undefined .*symbol|No rule to make|\*\*\*" "$log" |
            sed -E "s#$src/##; s#$home/out(-tests|-arm64|-wasm)?/##" || tail -n 40 "$log"
    else
        say "compiled cleanly"
    fi
    rm -f "$log"
    return "$status"
}

case "${1:-}" in
    setup) shift; setup "$@" ;;
    check) shift; check "$@" ;;
    *) echo "usage: kernel-toolchain.sh setup <worktree> <bare clone> | check <worktree> [--arch x86_64|tests|arm64|wasm|all] [--all | <file>...]" >&2; exit 2 ;;
esac
