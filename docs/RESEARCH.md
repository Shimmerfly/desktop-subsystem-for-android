# RESEARCH

이 문서는 결정을 내리기 위해 한 조사를 기록한다. 조사에 쓴 스크립트와 실험 폴더는 남기지 않고, 무엇을 확인했고 무엇을 결정했는지만 남긴다. 결정 자체는 INTENT에 있다.

이 문서의 INTENT와 SPEC ID는 2026-12-13에 다시 매긴 번호다. VM 구조에만 있는 결정과 요구사항은 `INTENT_legacy`, `SPEC_legacy`로 적는다. 옛 번호와의 대응은 INTENT §6과 SPEC §7에 있다.

## R1. stock WSL 커널에 binder를 외부 모듈로 올릴 수 있는가

질문: WSL이 배포하는 커널을 바꾸지 않고, binder(binderfs 포함)를 외부 모듈로 올릴 수 있는가.

답(2026-10-16): **upstream 드라이버로는 안 된다.** 드라이버가 쓰는 커널 심볼 가운데 stock WSL 커널이 모듈에 내보내지 않는 것이 있다. 드라이버를 고친 사본만 올라가고, 고치는 방법마다 비용이 있다.

### 확인한 버전

| 대상 | 버전 |
|---|---|
| WSL 커널(현재) | `linux-msft-wsl-6.18.54.1` (커밋 `d504d40a`) |
| WSL 커널(이전 계열) | `linux-msft-wsl-6.6.123.2` (커밋 `a07f9ea8`) |
| WSL | `microsoft/WSL` `master` `9a32b5ec` (2026-10-15). `packages.config`가 `Microsoft.WSL.Kernel` 6.18.54.1을 고정한다 |
| `.wslconfig` 문서 | MicrosoftDocs/WSL `WSL/wsl-config.md` (2026-10-16 확인) |

### 확인 방법

해당 태그를 받아 `Microsoft/config-wsl`로 `make modules_prepare`만 돌렸다(커널 전체 빌드는 하지 않았다). 그다음 `drivers/android/`의 소스를 트리 밖 모듈로 컴파일하고, `nm -u`로 필요한 심볼을 뽑아 트리 안에 `EXPORT_SYMBOL*`이 있는지 찾았다. `make LOCALVERSION=`을 줘야 git 체크아웃에서 release 문자열 끝에 `+`가 붙지 않아 vermagic이 맞는다. 표의 심볼은 모두 손으로 다시 확인했다. 정의는 있고 export는 없다.

### 결과

1. **binder는 stock 커널에 없고 모듈로 고를 수도 없다.** `config-wsl`에 `# CONFIG_ANDROID_BINDER_IPC is not set`이 있다(두 태그 모두). upstream `Kconfig`는 `ANDROID_BINDER_IPC`, `ANDROID_BINDERFS`, `ANDROID_BINDER_IPC_RUST`를 `tristate`가 아닌 `bool`로 선언한다. 그래서 "모듈로 빌드"는 언제나 소스 사본을 트리 밖에서 빌드한다는 뜻이다.
2. **`.wslconfig`의 `kernelModules`는 stock 커널과 함께 쓸 수 없다.** `kernel` 없이 `kernelModules`만 주면 WSL이 VM을 시작하지 않는다(`WslCoreVm.cpp`의 `MessageMismatchedKernelModulesError`, "Customised kernel modules were supplied without specifying a customised kernel."). stock 커널에서 남는 길은 VM이 뜬 뒤 배포판 안에서 `insmod`하는 것뿐이다.
3. **서명과 vermagic은 막지 않는다.** `CONFIG_MODULE_SIG`가 꺼져 있다. `CONFIG_MODVERSIONS=y`라 심볼마다 CRC가 맞아야 하지만, 같은 태그와 설정으로 빌드하면 맞는다. 대신 모듈 하나는 커널 release 하나에만 맞는다. WSL이 커널을 올릴 때마다 새로 빌드해야 한다.
4. **upstream 드라이버는 export되지 않은 심볼을 쓴다.**

   | 심볼 | 6.6.123.2 | 6.18.54.1 | binder가 쓰는 곳 |
   |---|---|---|---|
   | `security_binder_set_context_mgr`, `security_binder_transaction`, `security_binder_transfer_binder`, `security_binder_transfer_file` | 없음 | 없음 | LSM(SELinux) 검사 |
   | `task_work_add` | 없음 | 없음 | 받은 fd의 지연 close |
   | `close_fd_get_file` / `file_close_fd` | 없음 | 없음 | 위 지연 close에서 fd 표에서 파일을 꺼냄(6.8에서 이름이 바뀜) |
   | `can_nice` | 없음 | 없음 | 트랜잭션의 우선순위 상속 |
   | `__wake_up_pollfree` | 없음 | 없음 | 스레드 종료 시 epoll 대기자 깨우기 |
   | `init_ipc_ns`, `put_ipc_ns` | 없음 | 없음 | IPC 네임스페이스마다 binderfs 하나 |
   | `zap_page_range_single` | 없음 | 없음 | shrinker가 놓은 버퍼 페이지 unmap |
   | `list_lru_add`, `list_lru_del` | 있음 | 없음 | 빈 페이지 LRU(6.18은 `_obj` 변형만 export) |
   | `lock_vma_under_rcu` | 안 씀 | 없음 | shrinker의 lock-free VMA 조회 |

   6.6에서 6.18로 가며 빠진 심볼이 11개에서 14개로 늘었다. 이것이 유지 비용의 축소판이다.

   흔한 우회(실행 중에 주소를 찾기)에는 두 가지가 걸린다. `CONFIG_KPROBES=y`, `CONFIG_KALLSYMS_ALL=y`라 kprobe로 `kallsyms_lookup_name`을 찾을 수는 있다. 하지만 `CONFIG_X86_KERNEL_IBT=y`라, 커널 안에서 주소가 쓰이지 않는 함수는 objtool이 `ENDBR`를 봉인한다. 그런 함수를 찾은 포인터로 간접 호출하면 fault가 날 수 있다. IBT가 실제로 켜지는지는 CPU와 Hyper-V가 CET를 넘기는지에 달려 있어 실제 장비에서만 확인할 수 있다.

   ashmem은 관계없다. binder와 binderfs는 ashmem이 필요 없고 `CONFIG_MEMFD_CREATE=y`다.

### 선택지와 결정

| | 선택지 | 비용 | 얻는 것 |
|---|---|---|---|
| A | 고친 트리 밖 binder, export 안 된 심볼은 kprobe와 kallsyms로 실행 중에 찾음 | 커널 계열마다 binder fork, WSL 커널 release마다 빌드, VM 전체에 `ibt=off`가 필요할 수 있음, 내부 심볼이 예고 없이 바뀜 | stock 커널 유지, 사용자는 빌드하지 않음 |
| B | 고친 트리 밖 binder, export 안 된 호출을 export된 것으로 바꾸거나 뺌 | A와 같은 fork와 빌드. LSM 검사가 빠지고(binder에 SELinux 검사 없음), epoll 깨우기와 우선순위 상속은 근사치가 됨 | 내부 심볼 조회와 IBT 문제가 없음 |
| C | binder를 넣은 자체 커널을 `.wslconfig` `kernel`로 설치 | 사용자의 모든 WSL 배포판에 영향, WSL 커널 release를 직접 따라가야 함, 설정해 둔 동안 WSL 자체 커널 업데이트가 끊김 | upstream binder 그대로 |
| D | Microsoft에 `config-wsl`에서 binder를 켜 달라고 요청 | 시간이 걸리고 답은 우리 몫이 아님 | 문제 자체가 없어짐 |

**결정(소유자, 2026-10-16):** A부터 C 가운데 어느 것도 기본 경로가 되지 않는다. A와 B는 release마다 바뀌는 WSL 커널 내부에 기대고, C는 사용자의 모든 WSL 배포판을 바꾼다. 안드로이드는 binder를 넣은 자체 커널로 전용 경량 VM에서 돌린다(R2, INTENT_legacy D1과 D2). D는 함께 진행한다. 아래 부록 A가 이슈 초안이다. WSL 커널에 binder가 들어오면 VM 옆에 WSL 컨테이너 백엔드를 더할 수 있다.

### 확인하지 못한 것

- 실제 WSL VM에 모듈을 올려 보는 것과 IBT 확인. 조사 환경에 WSL과 Hyper-V가 없었다. 결과는 소스와 컴파일에서 나왔다.
- 커널 전체 빌드. 전체 빌드에서는 modpost가 `Module.symvers`로 심볼을 푼다. 여기서는 소스 검색으로 대신했다.

## R2. 안드로이드를 전용 경량 VM에서 돌릴 수 있는가

질문: binder를 stock WSL 커널에 올릴 수 없고 WSL 커널을 바꾸면 모든 배포판이 바뀐다. 그렇다면 binder를 넣은 자체 커널로 안드로이드만의 경량 VM을 돌리면서, WSA를 무겁게 만든 비용을 다시 들이지 않을 수 있는가.

답(2026-10-16): **WSL이 쓰는 것과 같은 Windows 기능으로 된다.** WSL을 가볍게 하는 요소(호스트로 메모리 반환, sparse 디스크, Hyper-V 소켓, 커널 직접 부팅)는 모두 Host Compute System(HCS) API의 공개된 옵션이다. WSL 전용이 아니다. 대가는 권한 있는 서비스가 필요하다는 점이다. HCS로 VM을 만들 수 있는 것은 관리자뿐이다.

### 근거로 삼은 자료

| 자료 | 버전 |
|---|---|
| HCS 문서, MicrosoftDocs/Virtualization-Documentation `virtualization/api/hcs/` | 커밋 `7db63dd9` (2026-10-07) |
| WSL 소스, `microsoft/WSL` (MIT) | `master` `9a32b5ec` (2026-10-15) |
| WSL 커널 설정, `Microsoft/config-wsl` | `linux-msft-wsl-6.18.54.1` |

### 결과

1. **HCS는 공개 API이고 WSL이 쓰는 것이다.** `computecore.dll`의 `HcsCreateComputeSystem`은 Windows 10 1809부터 문서화돼 있다. WSL은 `WslCoreVm::GenerateConfigJson`이 만든 JSON으로 같은 함수를 부른다. WSL 2는 Virtual Machine Platform만 켠 Windows 11 Home에서도 돈다. 그러니 WSL 2가 도는 곳에는 HCS가 있다. 이것은 두 사실에서 낸 추론이고 문서로 확인한 것은 아니다.
2. **VM은 관리자만 만들 수 있어서 서비스가 필요하다.** `HCS_E_ACCESS_DENIED`: 관리자나 Hyper-V Administrators 그룹만 VM에 접근할 수 있다. WSL도 SYSTEM으로 도는 `wslservice`가 사용자 대신 VM을 만든다. DSA도 같은 구조로, 설치 프로그램이 서비스를 등록하고 사용자 세션의 프로세스가 그 서비스와 이야기한다.
3. **메모리는 WSL과 같은 방식으로 호스트에 돌아간다.** WSL은 `Memory.AllowOvercommit`(페이지 파일로 뒷받침, 고정 할당 아님), `EnableDeferredCommit`(처음 쓸 때 commit), `EnableColdDiscardHint`(게스트가 빈 페이지를 돌려줌), 새 빌드에서는 `BackingPageSize = Small`을 켜고, 커널 명령줄에 `page_reporting.page_reporting_order=5` 또는 `9`를 넣는다. 게스트 쪽에는 `CONFIG_HYPERV_BALLOON`과 `CONFIG_PAGE_REPORTING`이 필요하다. WSA가 메모리를 놓지 않은 것은 VM이라서가 아니다.
4. **커널을 직접 부팅한다.** `Chipset.LinuxKernelDirect`가 `KernelFilePath`, `InitRdPath`, `KernelCmdLine`을 받는다. x64에서는 WSL도 이것을 쓴다. ARM64에서는 WSL이 UEFI로 부팅한다("Linux kernel direct boot is not yet supported on ARM64"). 나중에 ARM용 Windows를 지원할 때 걸리는 점이다. 자체 커널이라 binder가 들어가 있고, 안드로이드 init이 첫 프로세스가 된다. 리눅스 배포판도 LXC도 사이에 없다.
5. **Hyper-V 소켓은 VM마다 설정한다.** `HvSocket` 장치가 기본 bind/connect 보안 설명자와 서비스별 `ServiceTable`을 받는다. VM을 우리가 만들기 때문에 VM ID도 우리가 안다. WSL 경로에서 열려 있던 "WSL VM의 ID를 어떻게 알아내나" 문제가 없어진다.
6. **디스크: 읽기 전용 시스템 이미지와 sparse 데이터 디스크.** SCSI 연결이 `ReadOnly`와 `AlwaysAllowSparseFiles`를 받는다. 시스템 이미지는 업데이트가 통째로 바꾸는 읽기 전용 파일로, 사용자 데이터는 게스트에서 discard로 줄어드는 sparse VHDX로 둔다. 커지기만 하던 WSA 데이터 디스크 문제는 이것으로 다룬다. 실제 장비에서 재야 한다.
7. **호스트 폴더를 VM에 공유할 수 있다.** 스키마에 `Plan9`와 `VirtualSmb`가 있다. WSL은 Windows 드라이브를 Plan9(설정하면 virtio-fs)로 올린다. 다운로드나 사진 폴더를 안드로이드에 공유할 때 같은 방식을 쓸 수 있다.
8. **WSL의 새 컨테이너 VM은 binder 문제를 풀지 못한다.** `IWSLCVirtualMachineFactory`는 세션마다 HCS VM을 더 만들지만 언제나 WSL 커널로 부팅한다. 이미지를 바꾸는 `RootVhdOverride`는 "디버깅 전용"이다.

### 설계에서 바뀌는 것

| 영역 | WSL 컨테이너 | 전용 VM |
|---|---|---|
| 커널 | WSL 커널, binder 없음 | 자체 커널: WSL 커널 태그에 안드로이드 설정, binder 내장 |
| 그 위에서 도는 것 | WSL VM, 배포판, LXC, 안드로이드 | 안드로이드 init이 바로 |
| 사용자 WSL에 주는 영향 | 없음, 또는 커널을 바꾸면 모든 배포판 | 없음 |
| 격리 | 사용자 배포판과 커널 공유 | 자체 커널 |
| VM 생성 | WSL 서비스 | SYSTEM으로 도는 DSA 서비스 |
| 메모리 반환 | WSL 설정 | 같은 HCS 설정을 우리가 줌 |
| WSL도 같이 쓸 때 메모리 | VM 하나 | VM 둘: 커널 하나와 그 기본 메모리만큼 더, 측정 필요 |
| Hyper-V 소켓 VM ID | 알아내야 함 | 우리가 만들어서 앎 |
| 그래픽, 전송, 프로토콜, 세션, 컴포지터, HAL, 에이전트 | | 바뀌지 않음 |

이 조사 뒤 소유자가 INTENT_legacy D1과 D2를 전용 VM과 자체 커널로 바꿨다.

### Windows에서 확인할 것

1. Windows 11 Home에서 Virtual Machine Platform만 켜고, SYSTEM 서비스가 최소 `LinuxKernelDirect` VM을 `HcsCreateComputeSystem`으로 만든다.
2. 메모리 반환: 위 메모리 설정과 게스트 page reporting을 켠 상태에서, 게스트가 메모리를 놓으면 `vmmem` 프로세스가 줄어든다. 숫자와 장비를 기록한다.
3. Hyper-V 소켓: `GuestCommunicationServices` 레지스트리 항목 없이, VM의 ID와 위 보안 설명자로 호스트가 VM에 연결하고 VM의 연결을 받는다.
4. sparse 데이터 디스크: 게스트에서 데이터를 지우고 trim하면 VHDX 파일이 줄어든다.
5. WSL과 동시 실행: 안드로이드 VM과 WSL VM이 함께 돌고, 두 번째 커널만큼 늘어난 메모리를 잰다.

## R3. 두 디스크(읽기 전용 시스템 디스크와 사용자 데이터 디스크) 구조와 AOSP init 부팅 장치 인식

질문: INTENT_legacy D1과 D14는 시스템 이미지를 읽기 전용 공유 디스크로 두고 업데이트 때 통째로 바꾸며, 사용자 데이터는 별도의 데이터 디스크에 분리하도록 규정한다. 그러나 단일 디스크에서 두 디스크로 분리했을 때 AOSP init이 보조 디스크 파티션(/dev/block/by-name/userdata, /dev/block/by-name/metadata)을 찾지 못하고 멈추는 원인은 무엇이며, 이를 어떻게 해결할 수 있는가.

답(2026-10-24, 상태: 가설, 실기기 부팅 확인 전): **AOSP first-stage init은 부팅 디바이스(boot_devices) 아래의 블록 장치에만 `/dev/block/by-name/` 심볼릭 링크를 생성한다.** Hyper-V의 가상 SCSI 컨트롤러(storvsc)는 VMBus 버스 위에 존재하는데, 리눅스 커널의 VMBus 드라이버는 루트 디바이스(`vmbus_root_device`)를 ACPI 디바이스(`/sys/bus/acpi`)로 등록한다. AOSP init의 `DeviceHandler::FindPlatformDevice`는 디바이스 경로의 부모를 거슬러 올라가며 `/sys/bus/platform` 또는 `/sys/bus/amba`에 속하는지 확인하므로, VMBus 하위 디바이스는 플랫폼 디바이스로 인식되지 못한다. `androidboot.boot_part_uuid`를 넘기면 해당 파티션 UUID를 가진 단일 디스크만 부팅 디바이스로 예외 취급되어 두 번째 디스크가 완전히 무시된다.

가설과 해결책: 게스트 커널의 `drivers/hv/vmbus_drv.c`에서 VMBus 루트 디바이스를 ACPI companion이 아닌 플랫폼 디바이스(`pdev->dev`)로 등록하고, 이름을 `vmbus`로 지정(device_rename)한다. 이후 커널 명령줄에서 `androidboot.boot_part_uuid`를 제거하고 `androidboot.boot_devices=vmbus`를 지정하면, VMBus SCSI 컨트롤러에 연결된 두 디스크(LUN 0: system.vhdx, LUN 1: data.vhdx) 모두 플랫폼 부팅 장치로 인식되어 `/dev/block/by-name/*` 링크가 양쪽 디스크에 모두 구성될 것으로 예상한다.

### 근거로 삼은 자료

| 자료 | 버전 또는 커밋 |
|---|---|
| WSL 커널 소스 (`microsoft/WSL2-Linux-Kernel`) | `linux-msft-wsl-6.18.54.1` (`drivers/hv/vmbus_drv.c`) |
| AOSP `system/core/init` (`devices.cpp`, `block_dev_initializer.cpp`) | Android 16 / 17 AOSP latest release |
| Linux 커널 장치 모델 (`drivers/base/core.c`, `drivers/acpi/acpi_platform.c`) | 6.18 |

### 검증 방법

1. **커널 드라이버 분석**: `drivers/hv/vmbus_drv.c`의 `vmbus_acpi_add`가 `vmbus_root_device`를 `&device->dev`(ACPI 버스 디바이스)로 설정하는 지점을 확인했다. Device Tree 경로(`vmbus_device_add`)에서는 이미 `vmbus_root_device = &pdev->dev`로 플랫폼 디바이스를 쓰고 있음을 대조했다.
2. **AOSP init 부팅 장치 탐색 로직 확인**: `system/core/init/devices.cpp`의 `FindPlatformDevice`가 디렉터리 경로의 `subsystem` 링크가 `/sys/bus/platform`과 일치하는지 검사하는 구조를 확인했다. ACPI 버스에 속하면 `FindPlatformDevice`가 실패하고, `boot_devices` 매칭을 건너뛰어 `/dev/block/by-name/` 심볼릭 링크 생성이 누락된다.
3. **두 디스크 레이아웃 분리 구현**:
   - `system.vhdx`: `misc`, `vbmeta_a`, `vbmeta_system_a`, `vbmeta_system_dlkm_a`, `vbmeta_vendor_dlkm_a`, `boot_a`, `init_boot_a`, `vendor_boot_a`, `super`를 배치하고 읽기 전용으로 마운트한다.
   - `data.vhdx`: `metadata`(64 MiB)와 `userdata`를 담은 빈 GPT 템플릿(동적 VHDX)을 생성한다.
   - 커널 명령줄: `androidboot.boot_devices=vmbus`와 `blkdevparts=sda:...`를 전달한다.
4. **호스트 디스크 교체 경로 단순화 및 단일 디스크 하위 호환**: `system.vhdx`가 있는 경우 두 디스크를 연결하고, 기존 단일 디스크(`disk.vhdx`) 이미지인 경우 단일 디스크로 동작하도록 분기 처리했다.

### 현재까지 검증된 결과 (CI 및 단위 테스트)

1. **커널 패치 및 설정 검증**: `dsa/kernel/patches/vmbus-platform-device.patch` 적용 및 패치 검증 테스트(`test_android_config.py`)가 통과했다.
2. **이미지 생성 도구 검증**: `make-image.py`의 듀얼 디스크 분리 생성과 명령줄 생성 로직이 단위 테스트(`test_make_image.py`)를 통과했다.
3. **호스트 VM 구성 검증**: 두 디스크 이미지가 주어졌을 때 HCS SCSI 0번(읽기 전용 system.vhdx), 1번(쓰기 가능 data.vhdx)으로 정상 구성됨을 단위 테스트(`host_config.rs`)로 확인했다.
4. **단일 디스크 하위 호환 검증**: 기존 `disk.vhdx` 단일 디스크 이미지 역시 호스트가 그대로 인식하고 부팅 구성함을 단위 테스트(`host_config.rs`)로 확인했다.
5. **실기기 부팅 검증 항목(예정)**: 실기기 첫 부팅 시 콘솔 로그에서 `/sys/devices/platform/vmbus` 경로 확인, `hv_balloon`/`hv_pci`/메모리 핫애드 프로브 정상 동작 확인, `/dev/block/by-name/metadata` 및 `userdata` 마운트 성공 여부는 실기기 부팅 후 후속 변경에서 확인 결과를 기록한다.

### 결정

- 게스트 커널에 `dsa/kernel/patches/vmbus-platform-device.patch`를 적용한다.
- `make-image.py`는 `system.vhdx`와 `data.vhdx` 두 개의 VHDX를 빌드하도록 개편한다.
- 커널 명령줄에서 `androidboot.boot_part_uuid`를 제거하고 `androidboot.boot_devices=vmbus`를 기본으로 전달한다.
- 호스트 VM 구성은 SCSI 0번에 `system.vhdx`(ReadOnly: true), SCSI 1번에 사용자 데이터 디스크(ReadOnly: false)를 연결하되, 기존 단일 디스크 이미지 호환성을 유지한다.
- 실기기 부팅 검증 결과를 확인한 뒤 가설 상태를 검증 완료로 전환한다.

## R4. 게스트 메모리가 호스트로 돌아오지 않는 원인 (NFR-1, NFR-2)

코드와 이미지 설정, WSL 소스를 대조해 원인을 찾았다. 하드웨어에서 측정하지 않았다. 아래 절감량은 모두 추정치다.

### 확인한 자료

- WSL `master`의 `src/windows/service/exe/WslCoreVm.cpp` 1520-1543행과 `hcs_schema.h`
- WSL 커널 `linux-msft-wsl-6.18.54.1`의 `mm/vmscan.c` (`memory.reclaim`의 `swappiness=` 인자, 7738행)
- AOSP `android16-release`의 `libprocessgroup/profiles/cgroups.json` (메모리 컨트롤러는 cgroup v2), `system/sepolicy`의 `genfs_contexts` (`proc_page_cluster`), `ActivityManagerService.killAllBackgroundProcesses` (`CACHED_APP_MIN_ADJ` 이상만 끝낸다)
- `config-wsl`: `INIT_ON_FREE`, `PAGE_POISONING`은 꺼져 있어 부팅 때 전체 메모리를 건드리는 경로는 없다. THP는 `madvise`다. `LRU_GEN`은 꺼져 있다.
- 사용 PC의 `dsa-wm.log`: 창을 닫은 뒤 작업 집합을 비우는 동작은 실제로 일어난다 (224 MiB에서 0 MiB).

### 찾은 원인

1. HCS 문서에 `BackingPageSize`, `FaultClusterSizeShift`, `DirectMapFaultClusterSizeShift`가 없었다. WSL은 빌드 조건을 확인하고 이 셋을 설정하며, 메모 그대로 "vmmem을 낮추기 위한" 설정이다. DSA는 보고 단위만 128 KiB로 낮췄다. #136의 vmmem 2444 MB와 #145의 게스트 사용량 1.4-1.7 GiB 사이의 차이(약 700-1000 MB, 측정 시점은 다르다)가 이 원인과 맞는다.
2. 게스트는 메모리가 남으므로 커널이 스스로 스왑하지 않는다. zram이 켜져 있어도 비어 있고, 쉬는 프로세스의 익명 메모리는 그대로 남는다. 유휴 회수는 `drop_caches`뿐이었고, 캐시가 적으면 아예 건너뛰었다.
3. 유휴 회수는 데몬 시작 60초 뒤에 한 번뿐이어서 부팅 도중에 쓰이고, 그 뒤에는 작업이 열리기 전까지 다시 돌지 않았다.
4. 창이 모두 최소화된 `Dozing`에서는 데몬도 창 관리자도 작업이 열려 있다고 보고 아무것도 회수하지 않았다.
5. 사용자가 닫은 앱은 캐시 프로세스로 남는다. lmkd는 메모리 압박이 있어야 끝내는데, 유휴 게스트에는 압박이 없다.
6. ART의 힙 여유가 4 GiB 폰 값이다.
7. `memory.reclaim`을 `apps`, `system` 하위 그룹에 썼다. 이 파일의 소유자는 libprocessgroup이 정하므로 vendor_init이 열 수 있는지 코드만으로 확실하지 않다. 루트 그룹은 항상 존재하고 모든 프로세스를 포함한다.

### 결정과 추정 절감량

| 변경 | 추정 절감 | 근거 |
| --- | --- | --- |
| 작은 백킹 페이지와 64 KiB 폴트 | 500-1000 MiB | 위 vmmem과 게스트 사용량의 차이 |
| 유휴 시 cold 페이지를 zram으로 | 300-600 MiB | 익명 700-1000 MiB, LZ4 압축률 약 3배로 가정 |
| 닫힌 앱 종료 | 앱 하나당 30-70 MiB | zram으로 옮긴 뒤 남는 몫과 커널 자원 |
| ART 힙 여유 축소 | 40-100 MiB | 프로세스 약 25개, 각 1-4 MiB |
| 최소화된 창 작업 집합 비우기 | 창 하나당 약 40 MiB, 창 관리자 100-200 MiB | 앱 창 53 MB, 로그의 224 MiB |
| SecureElement 제거 | 약 15 MiB | 상주 프로세스 하나 |

`ro.config.low_ram`은 켜지 않는다. 멀티 윈도우가 꺼지는데, 모든 작업이 자유형 창이기 때문이다.

### 대가

- 작은 백킹 페이지는 게스트의 TLB 비용을 늘릴 수 있다. WSL과 같은 선택이다.
- 앱을 닫고 나면 다음 실행은 콜드 스타트다. `Dozing`에서 깨어날 때 zram 해제 시간이 더해진다. NFR-4에 영향이 있는지 측정해야 한다.
- 힙 여유가 줄어 할당이 많은 앱의 GC가 잦아진다.

### 코드만으로 확인하지 못한 것

- 위 절감량 전부. 특히 원인 1의 실제 크기. HCS의 기본 폴트 단위는 공개 문서에 없다.
- 실제 이미지의 `cgroups.json`과 `/sys/fs/cgroup/memory.reclaim`이 존재하는지. Android 17 빌드는 대상 파일을 내려받지 않아 보지 못했다.
- vendor_init이 그 파일을 쓸 수 있는지. 실패하면 init 로그에 남고 조용히 넘어간다.
- 재현 시 게스트 측 그래픽 버퍼: vkms dumb 버퍼는 shmem이고 매핑된 동안 스왑되지 않는다. `dsa memory`의 공유 메모리 줄로 크기를 본다.

## R5. 창 크기를 끄는 동안 프레임을 기다려도 되는가 (FR-4)

**기준과 방법.** 소유자 PC의 앱 창 로그(`%LOCALAPPDATA%\DSA\logs\dsa-app-window.log`, 2026-10-26부터 2026-10-29까지, #146 이전 빌드)에서 `stage=app.summary`의 `waited=` 값을 모아 보았다. 태스크 창이 크기를 받은 때부터 그 크기의 첫 프레임이 보일 때까지의 시간이다. 이 줄은 태스크마다 500 ms에 한 번만 남고, 그때는 창이 프레임을 기다리지 않고 앞서 나갔으므로, 드래그의 일부만 담은 표본이다. Intel Arc, Android 16 게스트, Clock과 Settings에서 나온 값이다.

**결과.**

| 표본 97개 | 값 |
|---|---|
| 중앙값 | 112 ms |
| 90번째 백분위 | 305 ms |
| 60 ms 안에 도착 | 11개 (11%) |
| 100 ms 안에 도착 | 40개 (41%) |

가장 빨랐던 구간의 창 요약은 중앙값 54 ms, 95번째 백분위 134 ms에서 180 ms다. 안드로이드가 프레임 간격 몇 개 안에 다시 그리는 경우에도 예산 60 ms와 거의 같고, 조금만 느려도 넘긴다.

**코드에서 확인한 것.**

- #146의 고정 예산 60 ms와 시간 초과 3회 포기로는 대부분의 드래그가 곧 늘이기로 떨어진다. 포기를 되돌리는 경로가 없어서(`should_wait`는 `timeouts < 3`일 뿐이고, 기다리지 않는 단계는 `step_ended`를 부르지 않는다) 그 드래그가 끝날 때까지 돌아오지 않는다.
- 게스트가 예산보다 조금 느리면 프레임은 도착하는데도 매 단계 시간 초과가 난다. 늦게 온 프레임이 도착할 즈음이면 창은 이미 다음 크기로 갔기 때문이다.
- #146은 `WM_SIZE` 안에서 기다린다. 그때는 창 사각형이 이미 바뀌었다. DWM이 그 메시지가 돌아올 때까지 새 사각형을 보여 주지 않아야 이 대기가 말이 되는데, 코드만으로는 확인할 수 없다. 보여 준다면 왼쪽과 위쪽 가장자리를 끄는 동안 그림이 밀리고 오른쪽과 아래쪽에 빈 띠가 남는다.

**결정.** 크기를 받기 전에 기다린다(`WM_WINDOWPOSCHANGING`). DWM이 어떻게 하든, 기다리는 동안 화면은 옛 창과 옛 프레임으로 온전하다. 새 크기의 프레임은 백 버퍼에 복사만 해 두고, 창이 크기를 받는 `WM_SIZE`에서 Present와 visual 커밋을 함께 한다. 예산은 태스크가 실제로 답한 시간의 1.5배를 50 ms에서 100 ms 사이로 맞춘다. 포기한 드래그는 250 ms 뒤부터 한 단계씩 다시 기다려 본다(실패할 때마다 두 배, 최대 2초). 그사이 예산 안에 온 프레임이 있으면 바로 기다리기로 돌아간다.

**실기에서 확인할 것.** 이 표본은 #146 이전 빌드의 값이다. 한 번에 크기 하나만 요청하는 지금의 드래그에서 답이 얼마나 빨라지는지, `budget=`이 어디에 자리 잡는지는 측정이 필요하다.

## R8. 앱 하나를 연 DSA의 메모리 내역과 줄일 곳 (NFR-1, NFR-2)

**기준.** 소유자 PC, develop dcbb771, Android `Active`, Settings 창 하나, `dsa memory`. 아래 절감량은 코드와 설정을 읽어 낸 추정치이고, 이 조사에서 빌드하거나 실행하지 않았다.

| 항목 | 측정값 |
|---|---|
| vm | 상주 670 MiB, private 1189 MiB |
| 창 관리자(dsa-wm) | 상주 119 MiB, private 501 MiB |
| 앱 창 | 38 MiB |
| 게스트 | 2908 MiB 중 809 MiB 사용. 페이지 캐시 276, 앱 익명 168, 커널과 나머지 336, zram 220 MiB를 62 MiB에 보관 |
| PSS 상위 | system_server 131, Settings 101, 에이전트 46, ext.services 28, media provider 23, permissioncontroller 18, networkstack 12, gceservice 12, devicelockcontroller 9, phone 9 |

**찾은 것과 바꾼 것.**

1. dsa-wm: 시작할 때 H.264, HEVC, VP9, AV1 디코더를 하나씩 열어 보았다(#181). 디코더마다 비디오 지원 D3D11 장치를 만들고 GPU의 미디어 드라이버를 프로세스에 올리며, 닫은 뒤에도 드라이버 DLL과 그 힙은 남는다. 이제 게스트가 처음 물을 때 자식 프로세스(`dsa-wm --probe-video`)가 확인하고 끝나며, 디코더는 게스트가 코덱을 열 때만 만든다. 추정 20-60 MiB(드라이버에 따라 다르다). 창이 하나도 보이지 않을 때는 작업 집합을 비우는 것에 더해 D3D11 장치를 `Trim`하고, 그 전후의 작업 집합, private, GPU 메모리(로컬, 비로컬)를 로그에 남긴다. 렌더러(gfxstream)는 게스트의 표면을 갖고 있어 내리지 않는다. 내리면 창을 다시 열 때 게스트 전체를 다시 그려야 한다.
2. 커널과 나머지 336 MiB: 이제 `dsa memory`가 `/proc/meminfo`의 SUnreclaim, KernelStack, PageTables, VmallocUsed, Percpu, CmaTotal, 휴즈 페이지, zram 저장분과 그 밖(드라이버, GPU와 DMA 버퍼)으로 나누고, 온라인 메모리 블록과 MemTotal의 차로 부팅 때 커널이 잡은 몫(코드, struct page, swiotlb, pstore)을 보인다. 2908 MiB는 3072 MiB VM에서 약 164 MiB가 빠진 값이다. struct page가 약 48 MiB(1.56%), ramoops는 1 MiB다. swiotlb는 Hyper-V의 VMBus 장치가 쓰지 않지만 끄는 것은 이 숫자를 본 뒤에 정한다.
3. 게스트 프로세스: Cuttlefish의 gceservice(`CuttlefishService`)는 이미지에서 뺀다. Cuttlefish 런처에 상태를 알리는 앱이고 DSA에는 그 런처가 없다. 기기 잠금(devicelock)은 기능을 내려 system_server가 서비스를 띄우지 않게 하고, 에이전트가 시작할 때 두 패키지가 남아 있으면 끈다. phone(TeleService)은 system_server가 부팅 때 바인딩하므로 남긴다. 캐시 프로세스 상한은 32에서 8로 낮춘다(`activity_manager_constants`). 추정 25-40 MiB.
4. 닫은 앱: 한 패키지의 마지막 창이 닫히면 에이전트가 그 앱을 끝내고(위젯이 놓여 있거나 포그라운드 서비스가 있으면 남긴다), 제어 데몬이 2초 뒤 캐시를 버리고 압축해 빈 페이지 보고로 호스트에 돌려준다. 앱마다 30-100 MiB가 몇 초 안에 돌아온다고 본다. 에이전트는 `closed <package>: returned N MiB in T ms`를 남긴다.
5. VM 크기: 호스트 메모리에서 Windows 몫(10%, 최소 2 GiB)을 뺀 값으로 키우는 경로와 `dsa settings set memory-limit`는 들어갔지만, 기본값(`auto`)은 소유자가 아래 대가를 결정할 때까지 지금의 3 GiB로 둔다(`SIZE_TO_COMPUTER`). 대가가 있다. 커널은 모든 메모리의 struct page를 부팅 때 만들고 채우므로, 최대 크기의 약 1.56%가 늘 상주한다. 32 GiB PC(VM 29.5 GiB)에서는 약 460 MiB로, 3 GiB일 때의 48 MiB보다 400 MiB 이상 많다. 이것은 NFR-2의 "대기 메모리가 눈에 띄게 늘지 않는다"와 충돌할 수 있으므로 실측해야 한다. 피하는 방법은 메모리를 작게 시작해 필요할 때 늘리는 것(Hyper-V의 메모리 핫애드, `hv_balloon`)인데, HCS로 만든 VM에서 쓸 수 있는지는 확인하지 못했다. 실측에서 늘어나면 사용자가 `dsa settings set memory-limit 8G`처럼 상한을 둘 수 있다.

**WSL과의 비교 (공개 자료, 측정 아님).** WSL2는 기본으로 호스트 메모리의 50%를 VM 최대 크기로 두고, 같은 struct page 비용을 낸다. 배포판 하나가 쉬고 있을 때 `vmmemWSL`은 공개된 사용자 보고에서 수백 MiB 수준이다. WSL은 `autoMemoryReclaim`(gradual은 cgroup 회수, dropcache는 캐시 버리기)과 빈 페이지 보고로 쓰지 않는 메모리를 돌려준다. DSA도 같은 장치(지연 커밋, 빈 페이지 보고, 차가운 페이지 힌트, 작은 백킹 페이지)를 쓴다. 차이는 안드로이드가 쉬는 동안에도 system_server와 앱 프로세스를 띄워 두는 데 있다. 그래서 목표는 프로세스 수를 줄이고 닫은 앱을 바로 끝내는 쪽이다.

**목표 (실측 전).** Settings 하나를 연 상태의 DSA 호스트 private 합 단기 400 MiB, 최종 250 MiB. 이번 변경 뒤 기대치는 dsa-wm private -20~-60 MiB, 게스트 프로세스 -25~-40 MiB, 닫은 앱마다 -30~-100 MiB(몇 초 안에)다.

**PC에서 잴 것.** `measure.ps1 -Part open`으로 Settings 하나를 연 상태의 각 프로세스 private와 `dsa memory`의 커널 내역을 기록한다. `-Part close`로 앱을 닫은 뒤 vm 상주 메모리가 몇 초 안에 얼마나 줄었는지 잰다. 32 GiB PC에서 `dsa settings set memory-limit 3G`와 `auto`를 바꿔 가며 `Dozing` 상주 메모리와 부팅 시간을 비교한다. `dsa-wm.log`에서 "no task window is shown" 줄의 GPU 메모리를 확인한다.

## R12. 실행 중 메모리를 늘리고 줄일 수 있는가 (NFR-1, NFR-2)

**질문.** VM을 처음부터 호스트 크기로 만들면 커널의 struct page가 최대 크기의 약 1.56%를 늘 차지한다(32 GiB PC에서 약 460 MiB). 작게 시작해 필요할 때 메모리를 더하고, 필요 없어지면 돌려줄 수 있는가.

**확인한 것 (코드와 공개 자료, 실행하지 않음).**

- DSA 커널(`config-wsl` 6.18.54.1 + `android.config`): `CONFIG_MEMORY_HOTPLUG=y`, `CONFIG_MEMORY_HOTREMOVE=y`, `CONFIG_MHP_DEFAULT_ONLINE_TYPE_ONLINE_AUTO=y`(더한 메모리를 커널이 바로 온라인으로 올린다), `CONFIG_MHP_MEMMAP_ON_MEMORY=y`, `CONFIG_HYPERV_BALLOON=y`, `CONFIG_PAGE_REPORTING=y`, `CONFIG_VIRTIO_MEM=m`. Hyper-V의 balloon 드라이버(`hv_balloon`)는 Dynamic Memory 프로토콜로 호스트의 핫애드 요청을 받아 메모리를 더하고(`hot_add` 매개변수, 기본 켜짐), 풍선을 부풀려 메모리를 돌려준다. virtio-mem은 모듈이고 Hyper-V에는 그 장치가 없다.
- HCS: microsoft/hcsshim의 `internal/uvm` `UpdateMemory`는 실행 중인 유틸리티 VM에 `ResourcePath: VirtualMachine/ComputeTopology/Memory/SizeInMB`, `RequestType: Update`, `Settings: <MiB>`인 modify 요청을 보내 메모리 크기를 바꾼다. 같은 요청을 `HcsModifyComputeSystem`으로 보낸다.
- WSL2: VM 최대 크기를 처음부터 정하고(기본 호스트의 50%), 빈 페이지 보고와 `autoMemoryReclaim`으로 돌려준다. 실행 중 핫애드는 쓰지 않는다. 같은 struct page 비용을 낸다.

**설계.** VM은 3 GiB로 시작한다. 제어 데몬이 2초마다 `/proc/meminfo`와 `/proc/pressure/memory`를 읽고, 부족하면 바로, 아니면 30초마다 `GuestMemoryPressure`를 보낸다. 호스트는 가용 메모리가 전체의 1/5(최소 512 MiB) 아래이거나 메모리 대기가 10% 이상이면 현재 크기의 절반(최소 1 GiB)을 더한다(5초 간격, 최대는 호스트 메모리에서 max(10%, 2 GiB)를 뺀 값 또는 사용자 상한). 30초 동안 여유가 있으면 쓰는 양의 1.5배(최소 1 GiB 여유)로 줄이고 시작 크기 아래로는 내리지 않는다. 앱을 닫으면 #210의 즉시 반환(앱 종료, 캐시 버림, 빈 페이지 보고)이 함께 동작한다.

**실기에서 확인할 것.** 이 경로는 실행해 보지 않았다.

1. 그 modify 요청을 이 VM(HCS 스키마 2.x, Linux 커널을 직접 부팅하는 VM)이 받는지. 거절하면 서비스 로그에 `memory: Android's memory could not be set to N MiB`가 남는다.
2. 받아들인 뒤 게스트 `MemTotal`이 실제로 늘어나는지. 30초 안에 늘지 않으면 `memory: Android's memory no longer grows`가 남고, VM은 시작 크기(3 GiB)를 유지한다. 이때 더 큰 고정 크기로 대신 시작하지 않는다. 그 결정은 소유자에게 묻는다.
3. 크기를 줄이는 요청에 `hv_balloon`이 풍선을 부풀리는지, `vmmem` 상주 메모리가 줄어드는지.
4. 측정: `measure.ps1 -Part grow -Package <무거운 앱들>`.

## R13. 크기를 끄는 동안 설정 앱이 늘어나 보이는 문제 (FR-4)

**기준.** 소유자 PC, develop dcbb771, 200% 배율, 설정 앱 창의 가장자리를 끌어 크기를 바꾼다. 소유자가 본 것: 예전보다 훨씬 낫지만, 설정 앱은 끄는 동안 내용이 늘어나 보인다. 아래는 코드를 읽고 낸 원인과 바꾼 것이며, 이 조사에서 빌드하거나 실행하지 않았다.

**원인.**

1. 표시 규칙. 새 크기의 프레임이 오기 전까지 창은 마지막 프레임을 창 크기로 늘렸다(`visual_scale`이 가로와 세로를 따로 맞췄다). R5의 대기 예산(50-100 ms)을 넘기면 창은 크기를 받고 늘린 프레임을 보인다. 설정 앱은 다시 배치하는 데 100 ms 안팎이 걸리므로(R5 표본의 중앙값 112 ms), 드래그의 대부분 단계가 예산을 넘기고 늘린 그림이 보인다. 가로와 세로의 비율이 다르게 늘어나 글자가 찌그러진다. Windows의 일반 앱은 크기를 바꾸는 메시지 안에서 다시 배치하므로 창과 내용이 늘 같은 크기다.
2. 크기 전달 속도. 드래그 중의 크기는 호스트(`coalesce`)에서 모아 마지막 것만 보내고, 에이전트(`TaskArranger`)는 앞 크기가 창 관리자에 반영(`bounds`가 바뀜)되면 바로 다음 크기를 준다. 반영은 프레임 하나 안쪽(16 ms 확인 주기)이지만, 앱이 그 크기로 그리는 데는 100 ms가 걸린다. 그래서 앱은 한 크기를 다 그리기 전에 새 크기를 계속 받는다. 크기마다 레이아웃이 새로 시작되고, 창 관리자는 크기가 바뀐 창의 다음 버퍼를 기다리는 동기화(BLAST sync)를 다시 건다. 사용자가 기다리는 프레임이 계속 뒤로 밀린다. 리사이즈 추적으로 확인할 수 있다. 이 원인이 맞다면 `stage=service.forwarded` 줄은 16-30 ms 간격으로 촘촘한데, 그 크기의 `stage=wm.frame`은 대부분 오지 않고 다음 크기로 넘어간다. 이 조사에서는 추적 로그를 받지 못해 코드로만 판단했다.
3. 이미 맞는 것. 드래그 중에는 화면 크기(dp)를 고정해 액티비티를 다시 만들지 않고(`resizeTaskLive`), 버퍼는 단계 크기로 잡아 대부분의 크기 변경에서 다시 만들지 않는다(#151). 이 둘은 그대로 둔다.

**처음 고친 것과 소유자의 판단.** 처음에는 마지막 프레임을 늘리지 않고 1:1로 두고, 창이 커져 드러난 곳은 프레임 가장자리 색으로 채우고, 작아지면 잘랐다. 소유자는 이것도 받아들이지 않았다. 늘리기, 채우기, 자르기 모두 창 크기와 그 안의 프레임 크기가 다른 순간을 만든다. 기준은 Windows의 일반 앱처럼 어느 순간에도 창 크기가 그 안에 보이는 프레임 크기와 같은 것이다.

**바꾼 것.**

1. 창은 그 크기의 프레임과 함께만 크기를 바꾼다(`FrameFollow`). 드래그 중 `WM_WINDOWPOSCHANGING`에서 제안된 크기는 게스트에 요청하고, 창의 실제 크기는 지금 보이는 프레임의 크기로 되돌린다(끌지 않는 쪽 가장자리는 제자리에 둔다). 다른 크기의 프레임이 오면 백 버퍼에 복사만 하고 창에 알린다(`WM_APP_FRAME_READY`). 창은 `SetWindowPos`로 그 프레임의 크기를 받고, `WM_SIZE`에서 그 프레임을 Present하고 visual을 커밋한다. 새 창 크기와 그 크기의 프레임이 한 커밋으로 화면에 닿는다. 창이 크기를 고른 뒤 받기 전에 온 새 프레임은 기다린다(최대 100 ms). 그래서 받는 크기의 프레임이 백 버퍼에서 지워지지 않는다. 프레임이 오지 않는 동안 창은 이전 크기에 머문다. 마우스는 앱이 그리는 속도로 따라간다.
2. #146과 #151의 대기 예산(`ResizeSync`)과 늘리기는 없앴다. 창이 프레임을 기다리며 메시지를 붙잡지 않으므로 드래그가 멈칫하지 않는다.
3. 드래그의 크기를 앱이 그리는 속도에 맞춘다(`ResizePacer`). 드래그 중의 크기를 하나 보낸 뒤, 앱이 그 크기의 프레임을 그릴 때까지(dsa-wm이 그 크기의 프레임을 받을 때까지) 다음 크기를 붙잡고, 풀리면 그동안 쌓인 것 중 마지막 크기만 보낸다. 앱이 그 크기를 끝내 그리지 않아도(게스트의 최소 크기 등) 150 ms 뒤에는 보낸다. 드래그를 끝내는 크기(live 아님)는 붙잡지 않으므로, 드래그가 끝난 크기에 정확히 닿는다. 붙잡힌 크기는 추적에 `stage=wm.request_held`로 한 번 남는다.
4. 입력과 접근성 좌표는 1:1이다. 창과 프레임의 크기가 늘 같기 때문이다.

**전후 비교 (추론, 실측 아님).** 전: 설정 앱은 100 ms마다 그릴 수 있는데 크기는 16-30 ms마다 바뀌었다. 앱이 그린 프레임은 이미 지나간 크기였고, 창은 늘린 프레임을 보였다. 후: 앱은 자기가 다 그린 직후에 가장 최근의 크기를 받는다. 창은 대략 100-150 ms마다 한 걸음씩 마우스를 따라가고, 그 사이에는 이전 크기와 이전 프레임 그대로다. 찌그러지거나 잘리거나 채운 그림은 없다. 대가는 느린 앱에서 창 가장자리가 마우스보다 뒤처져 보이는 것이다.

**참고 구현과의 비교.** Windows 창 작업의 참고였던 Kotlin/Native 창 구현(`thisisthepy/compose-multiplatform-core-extended`, `extended/window/windows-shared/c/win32_window.c`와 `win32_resize_sync.h`, `feat/win32-resize-sync` 브랜치, 2026-11-05에 읽음)을 코드로만 비교했다. 실행하지는 않았다.

- 기본 경로: 프레임을 그 크기를 바꾼 `SetWindowPos` 안의 `WM_SIZE`에서 그리고 Present한 뒤 `DwmFlush`로 DWM이 합성할 때까지 기다린다. 기다리지 않으면 단계가 DWM보다 빨리 쌓여, 새 사각형에 옛 크기의 그림이 보일 수 있다고 적혀 있다. DSA도 `WM_SIZE` 안에서 Present와 커밋을 하지만 `DwmFlush`는 없었다. 이것을 들였다. 프레임을 따라 크기를 받은 단계마다 `WaitForCommitCompletion` 뒤에 `DwmFlush`를 부른다.
- 더 강한 경로(선택 사항, `DXC_RESIZE_SYNC=1`, Windows 11): Windows 11 설정 앱과 XAML이 쓰는 비공개 크기 동기화다. user32 서수 2615(`EnableResizeLayoutSynchronization`)를 창과 크기 0인 자식 창에 켜고, `WM_WINDOWPOSCHANGED`에서 서수 2614로 동기화 토큰을 받는다. 그림은 스왑체인이 아니라 Windows.UI.Composition 그리기 표면에 그리고 `IDCompositionDesktopDevicePartner6::SynchronizedCommit(token)`으로 커밋한다. 그러면 DWM이 창 테두리를 그 커밋까지 붙잡는다. 참고 구현의 기록에 따르면 스왑체인의 Present는 토큰을 실은 커밋에 속하지 않아 구멍과 낡은 프레임이 보였다. DSA는 프레임이 올 때까지 창 크기 자체를 바꾸지 않으므로 이 차이가 작다. 남는 차이는 크기를 받는 한 단계 안에서 테두리와 스왑체인 Present가 다른 DWM 프레임에 닿을 수 있다는 점이다. 이 경로는 들이지 않았다. 비공개 서수와 vtable 슬롯에 기대고, 참고 구현에서도 선택 사항이며, 프레임 경로를 스왑체인에서 그리기 표면으로 바꿔야 하기 때문이다. PC 녹화에서 크기를 받는 단계에 어긋난 프레임이 보이면 다음 후보다.

**PC에서 잴 것.** 200% 배율에서 `dsa settings set resize-trace on`을 켜고 설정 앱 창의 오른쪽 아래 모서리와 왼쪽 가장자리를 각각 3초씩 끈다. `dsa-app-window.log`의 `stage=app.summary`에서 `waited=` 중앙값과 90번째 백분위를 R5의 표(112 ms, 305 ms)와 비교하고, `stage=app.frame_kept` 수를 본다. `dsa-wm.log`에서 `stage=wm.request_held` 수와 `stage=wm.request`의 간격을 본다. 끄는 동안 녹화해, 창 크기와 내용이 어긋난 프레임이 없는지, 손을 뗀 크기에 창이 정확히 멈추는지 확인한다.

## 부록 A. Microsoft에 낼 이슈 초안

R1의 선택지 D다. [microsoft/WSL](https://github.com/microsoft/WSL/issues)에 내는 이슈로, 아직 내지 않았다. 소유자가 낸다. 이슈는 영어로 내므로 본문은 영어로 둔다.

내기 전에 할 일:

- 현재 WSL 태그에서 크기 변화를 잰다(`size vmlinux`, binder 있을 때와 없을 때).
- 지금 binder와 binderfs를 켜는 데스크톱 배포판을 확인해 설정 파일을 인용하거나, 그 문장을 뺀다.
- 분석에 대한 링크를 공개된 위치로 바꾼다. 이 문서는 `develop`에만 있다.

---

**Title:** Enable `CONFIG_ANDROID_BINDER_IPC` and `CONFIG_ANDROID_BINDERFS` in the WSL kernel

**Summary**

Please build the binder IPC driver and binderfs into the WSL kernel:

```
CONFIG_ANDROID_BINDER_IPC=y
CONFIG_ANDROID_BINDERFS=y
CONFIG_ANDROID_BINDER_DEVICES=""
```

With an empty `ANDROID_BINDER_DEVICES`, the kernel creates no global binder device nodes.
Binder is reachable only through a binderfs instance that someone mounts, so a WSL
distribution that does not use it sees no change.

**Why**

Running Android userspace in a container (the approach of Waydroid on Linux desktops)
needs binder. On WSL today the only way to get it is to replace the kernel with `kernel=` in
`.wslconfig`. That affects every WSL 2 distribution the user has, stops the kernel updates
WSL ships, and is refused on machines whose policy disallows custom kernels.

A module is not a way out. Upstream declares `ANDROID_BINDER_IPC`, `ANDROID_BINDERFS` and
`ANDROID_BINDER_IPC_RUST` as `bool`, and `kernelModules` without `kernel` is refused by
design. Built out of tree against `linux-msft-wsl-6.18.54.1`, the driver imports 14 symbols
that the kernel does not export (among them the `security_binder_*` LSM hooks,
`task_work_add`, `file_close_fd` and `zap_page_range_single`), so it cannot load. Working
around that means looking up private symbols at run time, which breaks with kernel updates
and runs into IBT, which the WSL kernel enables.

**Cost and risk**

- Size: the binder driver, its allocator and binderfs, built in. To be measured on the
  current tag before submitting (`size vmlinux` with and without).
- Attack surface: binderfs sets `FS_USERNS_MOUNT`, so an unprivileged user namespace can
  mount an instance. This is the main point to discuss. Binder is the same code that runs on
  every Android device and is heavily fuzzed there, and it is already enabled in the kernels
  of mainstream desktop Linux distributions that support Waydroid (to be confirmed with
  current config files before submitting).
- Maintenance: none beyond following upstream; the driver is in mainline.

**What this enables**

Android userspace in a WSL container, sharing WSL's VM and memory management instead of
starting a second VM, for any project that wants it.

## 터치 지연의 구간별 원인 (FR-5)

**확인 대상**: develop 87e802d, gfxstream d047a572, mesa3d 224e91e3, 커널 `linux-msft-wsl-6.18.54.1`.

**방법**: 터치 메시지부터 화면까지 코드를 구간별로 읽었다. 이 조사에서는 빌드도 실행도 하지 않았으므로 아래에 시간을 적은 수치는 측정값이 아니다. 실측은 아래 절차로 한다.

**찾은 원인**

- 게스트 Vulkan 드라이버가 제출마다 앱의 host-visible 메모리 전부를 hvsocket으로 보냈다(패치 0003의 `flushShadowedMemory`, `VK_WHOLE_SIZE`). 앱이 쓰는 메모리에 비례해 프레임마다 전송량이 늘어나므로, 가장 유력한 원인이다. 이제 4 KiB 블록의 해시를 비교해 바뀐 블록만 보낸다. 해시는 블록마다 8바이트를 쓴다.
- 에이전트는 포인터 주입을 작업 조회나 앱 실행 같은 binder 호출과 같은 스레드에서 처리했다. 이제 전용 스레드에서 처리하고, 밀린 이동 이벤트는 최신 것으로 합친다.
- 게스트 커널이 `PREEMPT_NONE`이었다(`config-wsl`). 실시간 스레드도 커널 코드가 스스로 양보할 때까지 기다린다. 이제 `CONFIG_PREEMPT=y`이다.
- 모든 로그(`-b all *:V`)가 에뮬레이션 직렬 포트로 나갔다. 바이트마다 VM 밖으로 나가므로 프로세서 시간을 빼앗는다. 이제 `main,system,crash` 버퍼의 정보 수준 이상만 보낸다.
- `dsa-channeld`의 게스트에서 호스트 방향 프레임은 수신 대기(20 ms)가 끝나야 나갔다. 이제 방향마다 스레드를 둔다. 터치 이벤트 자체는 이 경로가 아니고, 새 창의 `TaskUpdated`와 `TaskFrames`가 이 경로다.
- 창이 없는 `dsa-wm`과 서비스는 Windows에서 백그라운드 작업으로 취급될 수 있고, 호스트 스레드에 우선순위 설정이 없었다. 이제 효율 스케줄링을 끄고 입력과 프레임 스레드의 우선순위를 올린다.
- 터치 창에 `TWF_WANTPALM`이 없어 손바닥 판별 지연이 생길 수 있었고, 길게 누르기 판별도 켜져 있었다. 둘 다 끈다.
- 스왑체인 버퍼가 2개라 DWM이 보여 주는 버퍼에 복사가 걸리면 다음 수직 동기까지 기다릴 수 있었다. 이제 3개다.

**원인이 아니라고 본 것**: 입력 스트림(`stream_input`, `Session::send_direct`)은 폴링과 응답 대기가 없다. hvsocket과 파이프의 대기는 이벤트로 깨어난다. 주입은 비동기 모드다. 표시 복사는 표시마다 최신 프레임만 남긴다.

**코드로 확인하지 못한 것**: 구간별 실제 시간, 앱별 host-visible 메모리 크기, Hyper-V 직렬 포트의 바이트당 비용, `TWF_WANTPALM`이 `WM_POINTER`에 미치는 효과, 유휴 뒤 회수된 페이지를 다시 읽는 비용(`memory.reclaim`, zram).

**측정 절차**

1. 호스트 설정의 `kernel_cmdline`에 `androidboot.hardware.dsa_input_trace=1`을 더하고, `%LOCALAPPDATA%\DSA\input-trace` 파일을 만든 뒤 DSA를 다시 시작한다.
2. 앱 창을 20번 누른다.
3. `uv run scripts/input-trace.py`로 모아 호스트 시계 순으로 합친다. 호스트 줄은 `%LOCALAPPDATA%\DSA\logs\*.log`와 `C:\ProgramData\DSA\logs\*.log`에서, 게스트 줄은 `dsa logcat -d -b all`에서 읽는다. 안드로이드 로그는 이제 파일로 남지 않고 메모리에만 있으므로(FR-21), 누른 직후에 모은다.

구간은 `app.pointer`, `agent.inject`, `driver.flush`, `hwc.frame`, `wm.frame`, `app.present` 순이다. 호스트와 게스트의 시계 차이는 합친 간격에 포함된다.

**결정**: 위 원인을 고친다(PR 참조). 수치 예산은 실측 뒤에 정한다.

## 터치 지연의 구간별 실측 (FR-5)

**확인 대상**: develop 7a20614, Windows 11, Intel Arc, Settings 앱, 새 데이터 디스크, 추적 켬. 게스트 로그(02:09~02:26)와 호스트 로그(02:35까지), 외부 화면 캡처 20회. 빌드 입력은 `aosp_cf_x86_64_only_phone-target_files-15581820`이다.

**방법**: `input-trace`, Davey, 서비스 로그를 시간순으로 합쳤다. 게스트 `mono`, HWUI 타임스탬프는 같은 `CLOCK_MONOTONIC`이므로 게스트 안에서는 직접 비교한다. 호스트와 게스트의 UTC 차이는 버튼을 뗀 이벤트(호스트에서 에이전트까지 3~4 ms)와 프레임(게스트에서 호스트까지 1 ms)으로 보아 수 ms 이내다. systrace가 없으므로 앱 내부의 대기 원인은 아래에서 추론이라고 표시한다.

**구간별 측정값**

| 구간 | 값 | 근거 |
| --- | --- | --- |
| 누름에서 첫 표시 (호스트 안) | 최소 23.7, 중앙 43.8, p95 54, 최대 56 ms | 20회, `app.pointer`에서 `app.present`까지. 누르기 전 350 ms쯤 프레임이 없었으므로 누름에 대한 반응이다 |
| 누름에서 화면의 첫 변화 (외부) | 최소 95, 중앙 136, p95 165 ms, 캡처 지연 10~20 ms 포함 | 같은 20회 |
| 첫 표시 뒤 프레임 간격 (400 ms 안) | 중앙 16.7, p90 28.7, p99 53.5, 최대 231 ms. 33 ms 이상 7%, 50 ms 이상 1.3% | 378개 |
| hwcomposer compose | 중앙 5.1, p90 13, p99 28.6, 최대 47.8 ms | 338개 |
| hwcomposer post, `app.present` | post 0.1~1.2 ms, present 중앙 0.8, p95 4.3 ms | 호스트 복사는 대기의 원인이 아니다 |
| 호스트 왕복 `wm.frame` | 중앙 0.8, p95 4, p99 8.6, 최대 510 ms | 3146개. 큰 값은 첫 프레임과 창 크기 변경 중에만 나온다 |
| 호스트에서 주입까지 | 누름 2회 29, 40 ms. 뗌 2회 3, 4 ms | 표본이 2개뿐이고, 20회 묶음의 첫 표시 44 ms와 맞지 않는다. 그 묶음의 게스트 로그는 없다 |
| `inject` | 16.1 ms 1회, 나머지 0.4~1.0 ms | 16.1 ms는 3분 넘게 쉰 뒤의 첫 누름이다 |
| 드라이버 스캔 | 제출마다 4~5 MB, 1.4~3.3 ms | 전송은 제출마다 8~25 KB, 0.3~0.5 ms |

**찾은 것 (증거 순)**

1. **오디오 스택 전체가 SELinux 거부 하나로 죽어 있었다.** `hal_audio_default`와 `mediaswcodec`가 만든 memfd는 `tcontext=tmpfs`이고 플랫폼 정책은 그 파일에 `getattr`만 준다. libcutils의 시험 `ftruncate`가 `Permission denied`로 실패하면("no memfd support") 그 프로세스는 ashmem으로 돌아가는데, DSA 커널에는 그 장치가 없다. 그 결과 FMQ가 무효(`mmap failed: 9`, `command FMQ is invalid`)가 되고, `openOutputStream`이 실패하며, 오디오 정책이 시작하지 못한다. 여기서 두 가지 낭비가 나온다.
   - `system_server`가 `listAudioPorts`를 초당 10번 재시도한다. 02:15 이후 직렬 로그 바이트의 77%가 이 줄이다.
   - 클릭할 때마다 `AS.SfxHelper`가 효과음을 다시 디코드하다 실패한다. 뗀 직후 여러 스레드가 코덱을 만들고 없애는 일이 55~160 ms 이어진다(02:24:52.26~52.42, 02:24:54.63~54.69). 앱이 클릭에 답해야 하는 바로 그때다.
2. **UWB.** `android.hardware.uwb` 기능은 선언되어 있는데 HAL APEX는 제거되어 있다. `system_server`의 스레드 2개가 부팅 내내 HAL을 기다리고, `servicemanager`는 초당 2번쯤 HAL을 시작하려고 스레드를 만든다. 직렬 로그의 16%다.
3. **`seriallogging`.** 없는 콘솔에 쓰므로 바로 끝나고 init이 5초마다 다시 시작한다. 194번 끝났고, 끝날 때마다 `flags_health_check`도 돈다.

**원인이 아니라고 본 것**

- 프레임 게시가 호스트 복사를 기다리는 시간: post는 1 ms 안팎이다.
- 호스트 복사와 표시 쪽 Present: `Present(0, 0)`이고 `took`이 작다.
- acquire fence: fence는 -1이다. 이 측정 당시에는 호스트가 이미지 해제를 대기열에 넣자마자 답했으므로, 패치 0008의 설명과 달리 렌더링이 끝났다는 보장이 없었다. 패치 0010(#151)부터 GPU 작업이 끝난 뒤 답한다. 이 때문에 앱의 present가 늦어질 수 있어 다음 측정에서 확인한다.
- 오디오 재시도의 CPU 자체: 초당 10번의 binder 호출은 작다. 낭비의 주된 부분은 직렬 포트 바이트인데, 바이트당 비용은 아직 측정하지 않았다.
- `SIGABRT`로 죽는 `main`: 이 로그에는 없다. 시그널로 끝난 서비스도 없다.

**1초 멈춤 (Davey 2건)**

Davey는 이 로그에 2건뿐이고 둘 다 액티비티 전환이다. 리플만 있는 20회에서는 최대 간격이 231 ms다.

- `duration=1093ms`: `SubSettings` 시작(52.186)부터 첫 순회(53.19)까지 메인 스레드가 페이지를 만든다. `Displayed +1s218ms`. Settings의 dexopt는 `verify`이므로 프로파일 없는 새 디스크에서 인터프리터와 JIT로 도는 첫 실행이다. 이 로그에는 두 번째 실행이 없어 첫 실행 비용을 빼 낼 수 없다.
- `DequeueBufferDuration=835ms`: 뒤로 가기 뒤 54.627부터 55.859까지 `hwc.frame`, `wm.frame`이 하나도 없다. 그 앞 compose는 1~5 ms이므로 호스트가 버퍼를 잡은 것이 아니다. `SurfaceFlinger`가 새 버퍼를 올리지 않은 것이다. AOSP의 BLAST 동기화는 전환이 끝날 때까지 참가 창의 버퍼를 묶어 두므로, 돌아갈 액티비티가 그릴 때까지 앱의 버퍼 3개가 소진되는 것으로 추론한다. 같은 때 `PendingStartActivityUids delay:1044ms`도 나온다. 추론이므로 다음 측정의 `waited`와 systrace로 확인한다.

**결정**: 위 1~3을 고치고, 소리가 호스트로 가는 경로가 없으므로 클릭 소리를 끈다(PR 참조). 드라이버 스캔은 고치지 않는다. 제출마다 2~3 ms이고, 앱이 언제 쓰는지 알릴 수단이 없어 건너뛰면 화면이 깨진다. 실측에서 다음 항목을 확인한다.

- 호스트 첫 표시 44 ms와 외부 첫 변화 약 120 ms 사이의 약 75 ms. `app.present` 뒤 DWM은 많아야 두 프레임이다. 나머지는 첫 프레임들에 눈에 띄는 변화가 없어서로 보인다. 마우스를 누를 때의 호버 해제와, 스크롤 안의 뷰가 누름 표시를 `ViewConfiguration.getTapTimeout()`(100 ms)만큼 미루는 것이 후보다. 스크롤 없는 버튼과 목록 행의 첫 변화 시간을 비교하면 갈린다.
- 앱이 쓰는 시간이 재지 않은 채로 남아 있으므로 `debug.sf.late.app.duration`을 줄이는 것은 보류한다. 놓치는 프레임이 늘 수 있다.
- 작업이 열린 동안의 `MostlyCache` 회수(02:21:53)는 익명 메모리 1 GiB를 zram으로 보내고 캐시를 버린다. 3분 뒤 첫 누름의 `inject=16.1`과 첫 페이지의 비용에 얼마나 기여하는지 재지 않았다.

## 클릭 반응의 100 ms와 300 ms 공백 (FR-5)

**확인 대상**: AOSP android16-qpr1-release 소스(GitHub 미러의 `platform_frameworks_base`, `platform_packages_apps_settings`), ART Service(LineageOS `android_art` lineage-23.0, 같은 Android 16 기반), androidx RecyclerView(androidx-main). 실측은 소유자 PC의 Android 16 이미지 16.0.0-15581820-7, 새 디스크, Settings 앱이다.

**실측 (PC 세션)**

- 누름에서 게스트 첫 `hwc.frame`까지 p50 26 ms(20회). 입력 경로는 병목이 아니다.
- 길게 누름에서 화면의 첫 픽셀 변화까지 p50 101 ms, 대부분 98~105 ms(20회). 이전 빌드는 136 ms였다.
- 20 ms 클릭에서 첫 픽셀 변화까지 419 ms(1회). 게스트 프레임은 누른 뒤 33, 67 ms에 나오고 384 ms까지 없다. 33, 67 ms 프레임에는 눈에 보이는 변화가 없다. 그 클릭의 `SubSettings` `Displayed`는 +314ms다.
- Settings는 ArtService 로그에서 `CompilerFilter=verify`다.

**방법**: 소스를 읽었다. 이 조사에서는 빌드도 실행도 하지 않았으므로, 아래의 시간은 소스의 상수이거나 계산이다.

**찾은 것**

1. **목록 행의 누름 표시는 탭 타임아웃만큼 늦게 시작한다.** `View.onTouchEvent`는 `ACTION_DOWN`에서 `isInScrollingContainer()`이면 `setPressed`를 바로 부르지 않고 `postDelayed(mPendingCheckForTap, mTapTimeoutMillis)`로 미룬다(View.java 18396~18411). 조상 중 하나라도 `shouldDelayChildPressedState()`가 참이면 그렇다. `ViewGroup`의 기본값이 참이고 RecyclerView는 이를 바꾸지 않으므로, Settings의 모든 행이 이 경로를 탄다. 마우스 원본(`SOURCE_MOUSE`)도 예외가 없다. 마우스를 다르게 다루는 곳은 보조 버튼의 상황 메뉴뿐이다(8372). 값은 프레임워크 리소스 `config_tapTimeoutMillis`(100)이고, 프로세스마다 한 번 읽는다(ViewConfiguration.java 1605~1639). 시스템 속성이나 `Settings.Secure`로는 바꿀 수 없다.
2. **Android 16의 리플은 처음 80 ms쯤 거의 보이지 않는다.** `RippleDrawable`은 `FORCE_PATTERNED_STYLE = true`(161)라 패턴 리플을 쓴다. 진입 애니메이션은 450 ms 동안 진행도를 0에서 0.5로 올리고(`RippleAnimationSession` 42, 175~186), 셰이더는 진행도 0.13까지 알파를 0에서 1로 올리며 반지름은 0에서 시작한다(RippleShader.java 102~122). 보간 곡선(0.4, 0, 0.2, 1)으로 계산하면, `setPressed` 뒤 33 ms에 알파 5%와 반지름 0.7%, 67 ms에 25%와 3.2%, 100 ms에 67%와 8.8%다. 짧은 클릭에서도 진입 450 ms는 줄지 않는다(`computeDelay`, 136~139). 이 상수들은 컴파일 시점 값이라 이미지로 바꿀 수 없다.
3. **누르기 직전의 호버 해제가 다시 그리기를 부른다.** `ACTION_HOVER_EXIT`는 `setHovered(false)`와 `refreshDrawableState()`를 거쳐, 리플 배경의 호버 표시(불투명도 0.2)를 80 ms 동안 선형으로 지운다(RippleDrawable 150, 832~884). 26 ms의 첫 프레임은 이것일 가능성이 높다(추론).
4. **클릭은 누름 표시를 기다리지 않는다.** `ACTION_UP`에서 `PerformClick`을 바로 `post`하고, 누름 해제만 64 ms 뒤로 미룬다(View.java 18333~18366). Settings의 `onPreferenceStartFragment`에서 `SubSettingLauncher.launch()`를 거쳐 `startActivity`까지, 지연을 넣는 코드는 없다. 클릭 뒤 300 ms 공백은 액티비티 시작과 첫 그리기이며, Settings 쪽이 일부러 기다리는 것이 아니다.
5. **ART는 첫 부팅에 앱을 컴파일하지 않는다.** 첫 부팅의 dexopt(`ArtManagerLocal.onBoot`)는 모든 패키지를 `pm.dexopt.first-boot`로 처리한다(`getDefaultPackages`, `REASON_FIRST_BOOT`). AOSP 기본값은 `verify`라서 검사만 하고, 앱은 인터프리터와 JIT로 돈다. 사용 중 모인 프로파일로 컴파일하는 백그라운드 dexopt 작업은 기기가 유휴이면서 충전 중이고 배터리가 부족하지 않을 때만, 하루 간격으로 돈다(BackgroundDexoptJob.java 135~143). 에이전트는 배터리가 없는 호스트에서 상태를 `UNKNOWN`으로 둔다. 그러면 JobScheduler가 충전 중으로 보지 않아 이 작업이 아예 돌지 않을 수 있다(추론, 확인하지 않음). `cmd package compile`은 root나 shell만 부를 수 있어서(`ArtShellCommand.enforceRootOrShell`) 에이전트가 대신할 수 없다.

**측정과 맞지 않는 점**: 1과 2만으로는 길게 누름의 첫 변화가 100 ms보다 늦어야 한다. `CheckForTap`은 뷰가 `DOWN`을 처리한 뒤 100 ms에 돌고, 그다음 프레임에서 시작한 리플은 몇 프레임 동안 거의 투명하다. 98~105 ms에 보이는 변화는 탭 타임아웃의 리플이 아니거나, 측정의 시작 시각이 게스트 주입 시각과 어긋나 있다. 다른 후보는 3의 호버 해제지만, 그것은 26 ms에 시작해 106 ms쯤 끝나므로 "첫 변화"와 잘 맞지 않는다. 호버 없이(누르기 전에 그 행 위로 움직이지 않고) 길게 누르면 갈린다.

**결정**

- 정적 프레임워크 오버레이로 `config_tapTimeoutMillis`를 0으로 둔다(PR 참조). 대가로, 터치로 목록을 스크롤하기 시작하면 손가락이 터치 슬롭을 넘을 때까지 행이 눌린 것으로 보인다.
- 첫 부팅 dexopt는 바꾸지 않는다. `speed-profile`로 바꾸는 안을 #157에 넣었다가 뺐다. 이미지 빌드가 세어 보니 프로파일을 싣고 온 앱이 0개라서 첫 부팅에 컴파일되는 앱이 없었고, 아래 측정에서 같은 화면을 다시 열어도 클릭 지연이 줄지 않았기 때문이다. 컴파일은 이 지연의 원인이 아니다.
- 시스템 앱 전부를 `speed`로 첫 부팅에 컴파일하는 것도 같은 이유로 하지 않는다.
- 리플의 모양과 속도(2)는 프레임워크 상수라 이미지에서 줄일 수 없다.
- 추적을 더한다. 입력 추적을 켜면, 에이전트가 뗀 지 1초 뒤 그 앱의 `gfxinfo framestats`를 읽어 프레임마다 메인 스레드(`late`, `input`, `animation`, `traversal`, `record`)와 렌더 스레드(`sync`, `issue`, `swap`, `dequeue`, `gpu`) 시간을 `input-trace stage=app.frame` 줄로 남긴다. `dsa-trace.rc`는 모든 앱의 메인 스레드가 16 ms 이상 걸린 메시지를 `Slow dispatch`로 남기게 한다.

**뒤이은 측정 (PC 세션, 소유자 PC, Android 16 이미지, Settings)**

- 클릭에서 화면의 첫 변화까지 101~569 ms, 중앙값 231 ms(13회). 같은 화면을 다시 열어도 줄지 않는다.
- 길게 누르는 동안 앱의 메인 스레드는 대개 2 ms 이하다.
- 그러므로 앱 코드의 실행 시간(컴파일 여부 포함)은 이 지연의 큰 몫이 아니다. 남은 후보는 앱이 그린 프레임이 화면에 닿기까지의 경로(SurfaceFlinger, hwcomposer, 호스트 합성)와 리플이 보이기까지의 시간이다.

**다음 측정에서 확인할 것**

- 오버레이를 넣은 빌드에서 길게 누름의 첫 변화와, 호버 없이 누를 때의 첫 변화.
- `app.frame`의 `late`가 큰 프레임과 같은 때의 `Slow dispatch` 줄: 액티비티 시작의 어느 단계가 메인 스레드를 잡는지.
- 백그라운드 dexopt가 이 VM에서 실제로 도는지(ArtService의 `bg-dexopt` 로그).

## 앱이 프레임을 끝낸 뒤 화면에 닿기까지 (FR-5)

**확인 대상**: feat/touch-latency 8b0558f(#157) 위의 이 브랜치. AOSP SurfaceFlinger의 기본값은 android16-qpr1-release 소스(`VsyncConfiguration`, `FrameTracker`)로 읽었다.

**방법**: 앱이 프레임을 끝낸 뒤 호스트가 그 프레임을 보여 주기까지의 코드를 읽었다. 이 조사에서는 빌드도 실행도 하지 않았다. 아래의 프레임 수는 코드와 기본값에서 계산한 것이고 측정값이 아니다. 측정은 이 PR이 더한 추적으로 한다(`dsa/guest/image/README.md`의 "Tracing a click").

**확인한 것**

1. **SurfaceFlinger의 vsync 설정.** `make-image.py`는 `debug.sf.*`와 `ro.surface_flinger.*`를 하나도 두지 않는다. 그러면 SurfaceFlinger는 작업 시간 방식의 기본값을 쓴다. 앱과 SurfaceFlinger의 작업 시간이 둘 다 vsync 주기 하나이므로, 앱은 화면에 나갈 vsync보다 두 주기 앞에 깨고 SurfaceFlinger는 한 주기 앞에 깬다. 60 Hz에서 앱이 그리기 시작해 SurfaceFlinger가 표시하기까지 최소 33 ms다. 이것은 AOSP 기기와 같은 값이며 잘못된 설정이 아니다. 줄이면 앱이나 SurfaceFlinger가 시간 안에 끝내지 못한 프레임을 놓친다.
2. **hwcomposer의 vsync 스레드.** `VsyncThread`는 `CLOCK_MONOTONIC`의 주기 격자에 맞춰 깨어 콜백을 부르고, 놓친 주기는 건너뛴다. 타임스탬프는 깨어난 시각이 아니라 격자 위의 값이다. 지연을 더하는 곳은 보이지 않는다.
3. **present와 `FramePipeline`.** `submit`은 앞 프레임의 호스트 작업이 끝나기만 기다리고, 이번 프레임은 기다리지 않는다. SurfaceFlinger는 release fence 없이 버퍼를 돌려주므로, 앞 프레임의 버퍼를 호스트가 다 읽기 전에 다음 present가 돌아가면 안 된다. 그러므로 이 대기는 정확성을 위한 것이다. 호스트 왕복(`wm.frame`)이 한 주기보다 짧으면 SurfaceFlinger의 다음 프레임을 막지 않는다. 앞 측정에서 그 왕복은 중앙 0.8 ms, p99 8.6 ms였다.
4. **호스트 창 관리자.** `hosts.rs`는 프레임마다 창 호스트에 알리고, 창 호스트가 공유 텍스처에서 복사를 끝냈다는 답을 기다린다. 쌓이는 큐는 없다.
5. **창 호스트의 스왑체인.** 버퍼 3개, `DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL`, `Present(0, 0)`이고, 프레임 지연 대기 객체는 쓰지 않는다. flip 모델에서 sync interval 0으로 올린 present는 DWM이 수직 동기마다 하나씩 보여 준다. 한 주기 안에 present가 둘 들어오면 하나가 큐에 남는다. 게스트도 같은 60 Hz로 프레임을 내므로, 한번 쌓인 present는 줄지 않고 프레임마다 한 주기씩 늦게 보일 수 있다(추론). 버퍼가 3개이므로 큐는 많아야 두 프레임, 약 33 ms다.

**결정**

- 코드만으로 확실한 원인은 찾지 못했다. 그래서 이 PR은 고치지 않는다. 1을 줄이는 것과 5에 프레임 지연 대기를 넣는 것은 둘 다 프레임을 놓치거나 렌더러를 막는 대가가 있다. 측정이 그 구간을 원인으로 보여 줄 때 정한다.
- 대신 한 클릭의 전 구간을 호스트 시계 하나에 놓는 추적을 더한다. 호스트의 모든 줄에 성능 카운터 시각(`host=`)을 넣는다. 서비스는 초당 한 번 게스트 데몬과 시계를 맞춰 `clock` 줄을 남긴다. 창 호스트는 스왑체인의 프레임 통계로 실제 표시 시각(`app.shown`)을 남긴다. 에이전트는 SurfaceFlinger의 레이어별 시각(`sf.frame`)을 남긴다. `scripts/input-trace.py`가 이 줄들을 합친다.

**측정으로 답할 질문** (합친 추적의 구간 이름)

- 앱이 그린 프레임이 SurfaceFlinger의 표시까지 몇 주기 걸리는가: `app.frame`의 의도 vsync와 `total`에서 `sf.frame`의 `actual`까지. 두 주기(33 ms)를 크게 넘으면 1의 설정보다 버퍼 대기(`dequeue`)나 BLAST 동기화를 의심한다.
- SurfaceFlinger의 표시에서 hwcomposer의 게시까지: `sf.frame`의 `actual`에서 `hwc.frame`까지. `waited`가 크면 3의 대기가 막고 있는 것이다.
- 호스트 present에서 실제 표시까지: `app.present`에서 `app.shown`까지. 계속 한 주기보다 크면 5의 큐가 쌓인 것이고, 이때 프레임 지연 대기나 `SetMaximumFrameLatency(1)`을 검토한다.
- 누름 뒤 첫 프레임이 언제 그려지는가: `agent.inject`에서 첫 `app.frame`까지. 100 ms 근처면 탭 타임아웃 오버레이가 적용되지 않은 것이다.
- 스왑체인이 프레임 통계를 주지 않으면 창 호스트 로그에 한 번 남는다. 그때는 `app.shown` 대신 외부 캡처로 이 구간을 잰다.

## 클릭 지연 경로 재점검과 Esc, 창 높이 (FR-4, FR-5, FR-16)

**확인 대상**: develop f3be88e. 코드만 읽었고 빌드도 실행도 하지 않았다. 아래 시간은 측정값이 아니다.

**방법**: 호스트 창의 입력(`app_window/pointer.rs`, `keys.rs`)부터 제어 채널(`dsa-channeld`의 `pump`), 에이전트(`ChannelClient`의 `intercept`, `PointerQueue`, `AndroidInputInjector`), hwcomposer(`VsyncThread`, `FramePipeline`), 창 관리자(`hosts.rs`), 창 호스트의 표시(`present.rs`)까지 대기열, 타이머, 폴링, vsync 대기를 찾았다.

**찾은 것**

- 입력 경로에는 지연을 더하는 곳이 없다. `dsa-channeld`의 두 방향은 각자 스레드에서 이벤트로 깨어나고, 20 ms 대기는 멈춤 확인용이라 프레임이 오면 바로 돌아온다. 포인터 프레임은 에이전트의 주 스레드를 거치지 않고 입력 스레드로 바로 가며, 주입은 비동기다. 키는 주 스레드를 거치지만 클릭 지연과는 관계가 없다.
- 창 호스트의 `Present(0, 0)`은 flip 모델의 컴퍼지션 스왑체인이다. sync interval 0에서는 DWM이 다음 vsync 전에 더 새 present가 오면 앞의 것을 버린다(PresentMon의 `Discarded`). 앞 절에서 걱정한 present 큐 누적은 이 경우 생기지 않는다고 본다(추론). 그래서 `SetMaximumFrameLatency`는 넣지 않는다. 넣으면 복사 스레드가 막혀 게스트의 다음 프레임이 늦어진다.
- 남은 큰 몫은 앞 절과 같다: Settings 행의 탭 타임아웃(오버레이로 0), 처음 80 ms쯤 거의 보이지 않는 리플, 클릭 뒤 액티비티 시작과 첫 그리기(약 300 ms). 마지막은 앱이 쓰는 시간이라 입력 경로를 고쳐서 줄지 않는다. 코드로 정당화할 수 있는 새 수정은 찾지 못했다. 측정은 `scripts/input-trace.py`로 `agent.inject`, `app.frame`, `sf.frame`, `hwc.frame`, `app.present`, `app.shown` 구간을 나눠 한다.

**Esc**: 에이전트는 `KEYCODE_ESCAPE`를 그대로 넣었다. 프레임워크의 키 맵(`Virtual.kcm`)은 앱이 처리하지 않은 Escape를 Back으로 바꾸지만, 그 대체 키는 앱이 키를 거절한 뒤 입력 디스패처가 만들며, 주입한 키에서 일어나지 않을 수 있다(실측에서 Settings 하위 페이지가 돌아가지 않았다). 이제 수정 키 없는 Esc는 에이전트가 처음부터 `KEYCODE_BACK`으로 넣는다. 대가로 Escape를 직접 보는 앱은 수정 키 없는 Esc를 받지 못한다. Shift, Ctrl, Alt, Meta와 함께 누른 Esc는 Escape로 남는다.

**창 높이**: 게스트 디스플레이는 모니터 기록이 있으면 가장 긴 변의 정사각형이지만, 기록이 없으면 이미지 기본값 1920x1080이 남았다. 태스크는 디스플레이보다 클 수 없으므로 그때 창 높이가 1080에서 멈춘다. 이제 기록이 없어도 1920 정사각형으로 둔다.

## R6. 커널 명령줄에서 같은 `androidboot` 값을 두 번 주면 어느 쪽이 이기는가 (FR-4)

**배경**: 게스트 디스플레이 크기를 호스트가 정하려면, 이미지의 `kernel_cmdline`에 이미 있는 `androidboot.dsa.display_width` 뒤에 값을 덧붙이면 되는지 확인해야 했다.

**확인 방법**: AOSP `system/core/init/property_service.cpp`(`android16-release`)를 읽었다. 실제 부팅으로는 확인하지 않았다.

**결과**:
- `PropertyInit`은 `ProcessKernelDt`, `ProcessKernelCmdline`, `ProcessBootconfig` 순으로 부른다.
- `PropertySet`은 `ro.*` 속성을 한 번만 쓰게 하고, 다시 쓰면 "Read-only property was already set"으로 거절한다.
- 따라서 **앞의 값이 이긴다**. 뒤에 덧붙인 값도, bootconfig의 값도 이미지의 명령줄 값을 덮지 못한다.

**결정**: 호스트는 이미지의 너비와 높이 단어를 지우고 자기 값을 넣는다(`dsa_host_core::guest_display::with_display_size`).

## 게스트 로그를 채우던 두 오류: wakeup 통계와 cgroup 이동 (FR-5, FR-10)

**확인 대상**: 안드로이드 16 이미지(`aosp_cf_x86_64_only_phone` 15581820), WSL 커널 `linux-msft-wsl-6.18.54.1`(`config-wsl`, `kernel/cgroup/cgroup-v1.c`, `drivers/base/power/wakeup_stats.c`). 실제 PC의 콘솔 로그(54,227줄, 2026-11-01)와 이미지의 `plat_sepolicy.cil`, `cgroups.json`, `task_profiles.json`, `init.rc`를 읽었다. 고친 커널은 이 기기에서 부팅해 보지 않았다.

### `Error opening wakeupN/<stat> for wakeupN: Permission denied`

- **무엇이었나**: `android.system.suspend-service`가 `/sys/class/wakeup/wakeup0`부터 `wakeup4`까지 다섯 개의 통계 파일을 열 때마다 거절당했다. 감사 로그는 모두 `scontext=u:r:system_suspend:s0 tcontext=u:object_r:sysfs:s0 tclass=file`이다(이 로그의 거절 336건 중 203건).
- **원인**: 플랫폼 정책은 `/class/wakeup`과 `/sys/devices/virtual/wakeup`만 `sysfs_wakeup`으로 붙인다. `/sys/class/wakeup/wakeupN`은 링크이고, 장치가 가진 wakeup 소스의 실제 노드는 그 장치 아래(`<장치>/wakeup/wakeupN`)에 있다. genfscon은 실제 경로로 붙으므로 그 노드는 그냥 `sysfs`다. Cuttlefish와 goldfish는 자기 장치 경로를 vendor 정책에 나열하지만, Hyper-V 게스트의 장치는 VMBus 인스턴스 GUID와 호스트의 ACPI 표(`rtc_cmos PNP0B00:00`, `alarmtimer`, `hyperv_keyboard` 등)로 이름이 정해져 호스트 버전에 따라 바뀐다. 고정된 경로 목록으로는 붙일 수 없다.
- **고친 것**: `dsa/kernel/patches/wakeup-sources-virtual.patch`가 wakeup 소스 장치를 부모 없이 만든다. 그러면 모든 wakeup 소스가 `/sys/devices/virtual/wakeup/wakeupN`에 생기고, 플랫폼 정책이 이미 `sysfs_wakeup`으로 붙인다. 잃는 것은 소스 노드의 `device` 링크뿐이고, 장치의 `power/wakeup` 파일은 그대로다. `check-image.py`는 정책에 두 genfscon이 없으면 이미지를 거절한다.
- **다른 sysfs**: `/sys/power/wakeup_count`(`sysfs_power`)와 `/sys/power/suspend_stats`(`sysfs_suspend_stats`)는 플랫폼 정책에 있고 `CONFIG_PM_SLEEP=y`라 존재한다. `/sys/kernel/wakeup_reasons`는 안드로이드 공통 커널에만 있어 부팅에 한 번 "No such file"이 남는다. 반복되지 않으므로 그대로 둔다.

### `libprocessgroup: Failed to add task into cgroup`

- **무엇이었나**: 이 줄 바로 앞에 `AddTidToCgroup failed to write '<pid>'; path=foreground|background|top-app|; process: Permission denied`가 있다(237건). 쓰는 쪽은 system_server(`SchedulingPolicyService`, `ActivityManager`)다. SELinux 거절은 없다.
- **원인**: 커널 설정에는 빠진 컨트롤러가 없다. `config-wsl`에 `CGROUPS`, `CPUSETS`, `CGROUP_SCHED`, `FAIR_GROUP_SCHED`, `BLK_CGROUP`, `CGROUP_FREEZER`, `MEMCG`가 있고 `UCLAMP_TASK(_GROUP)`은 DSA가 켠다. 이미지의 `cgroups.json`은 blkio, cpu, cpuset을 v1으로(`/dev/blkio`, `/dev/cpuctl`, `/dev/cpuset`), freezer와 memory를 v2(`/sys/fs/cgroup`)로 올린다. 막힌 곳은 v1의 `cgroup.procs` 쓰기 권한이다. 업스트림 `__cgroup1_procs_write`는 root이거나 대상 태스크와 같은 사용자일 때만 옮기게 한다. system_server(uid 1000)가 다른 uid의 앱을 옮기면 `EACCES`다. 안드로이드 공통 커널은 여기에 `CAP_SYS_NICE` 예외를 더한다.
- **고친 것**: `dsa/kernel/patches/cgroup-v1-sys-nice.patch`가 같은 예외를 넣는다. 파일을 연 쪽의 자격(`file_ns_capable(of->file, ...)`)으로 확인하므로 상속된 fd로 우회할 수 없다. 앱이 foreground와 top-app의 cpu, cpuset 그룹에 들어가므로 포그라운드 앱의 스케줄링 힌트(uclamp)도 다시 적용된다. `android.config`는 위 컨트롤러를 이름으로 적어, `config-wsl`이 하나를 빼면 빌드가 실패한다.
- **memory.reclaim**: memory 컨트롤러는 v2에 그대로 있고 이 패치는 v1 쓰기만 바꾼다. `dsa-channeld.rc`의 `/sys/fs/cgroup/memory.reclaim` 쓰기는 영향을 받지 않는다.
- **`ServiceCapacityLow`**: `dsa-hwcomposer.rc`의 이 프로필은 cpuset `system-background`에 들어가는 것이다. `init.rc`가 이 그룹에 모든 CPU를 복사하므로 컴포저가 쓸 CPU는 줄지 않는다. AOSP의 컴포저 서비스(ranchu 등)도 같은 줄을 쓴다. init이 root로 쓰므로 이번 오류와도 관계가 없다. 그대로 둔다.

**실제 PC에서 확인할 것**: 위 두 로그 줄이 사라지는지, `cat /proc/cgroups`에 cpu, cpuset, blkio, memory, freezer가 켜져 있는지, `ls -Z /sys/class/wakeup/`의 대상이 `/sys/devices/virtual/wakeup/`이고 `sysfs_wakeup`인지.

## 부팅 로그의 시스템 서비스 오류, 감사 로그 홍수, 낡은 패키지 상태 (FR-1, FR-6, FR-14)

**확인 대상**: 안드로이드 16 이미지(`aosp_cf_x86_64_only_phone` 15581820, `16.0.0-15581820-7`), develop `dcbb771`. 실제 PC의 콘솔 로그(`android-<SID>.log`, 14,937줄, 2026-11-04, 부팅 두 번)와 같은 커밋의 `DsaAgent.apk`(`resources.arsc`, 바이너리 매니페스트)를 읽었다. 고친 이미지는 이 기기에서 부팅해 보지 않았다.

**결과와 결정**:

| 로그 | 건수 | 누가, 왜 | 결정 |
| --- | --- | --- | --- |
| `E SystemServiceRegistry` `dropbox` | 12건(줄 약 240) | system_server가 부팅 초기의 WTF를 DropBox에 넣으려 했지만 `DropBoxManagerService`가 4 ms 뒤에 시작했다. | 무해. AOSP의 시작 순서이고 DSA가 뺀 서비스가 아니다. 서비스는 곧 떠서 이후 기록은 들어간다. |
| `carrier_config` | 10건 | Wi-Fi(`WifiServiceImpl`), 시간대 감지 등이 `CarrierConfigManager`를 찾는다. 이미지에 전화 기능(rild)이 없다. | 무해. 호출하는 쪽이 null을 처리한다. WSA에도 전화 기능은 없었다. |
| `jobscheduler` | 2건 | `SettingsProvider.scheduleWriteFallbackFilesJob`이 JobScheduler보다 먼저 불렸다. | 무해. 시작 순서. |
| `uwb`, `thread_network` | 각 1건 | 연결 서비스의 초기화. UWB와 Thread HAL APEX는 DSA가 뺐다(`REMOVED_APEXES`). | 무해. 한 번만 묻고 기능이 없다고 판단한다. WSA에도 없었다. |
| `trust`, `virtualdevice`, `supervision`, `keyguard` | 각 1건 | `SystemServer.startOtherServices`, `ProtectedPackages.isSupervisionPackage`가 서비스 시작 전에 매니저를 만들었다. | 무해. 시작 순서. |
| `E InputMethodManagerService: Meta-data does not start with input-method tag` | 1건 | 아래 "낡은 패키지 상태". 호스트 입력기가 등록되지 않아 텍스트 입력이 안 된다. | 고침: 이미지마다 지문을 바꾼다. |
| `W DsaAgent` `MANAGE_ROLE_HOLDERS`, `MANAGE_NOTIFICATION_LISTENERS` 거절 | 각 1건 | 같은 원인. 새 에이전트가 요청한 권한이 부여되지 않았다. | 고침: 같은 변경. |
| `W DsaAgent` `User 0 must be unlocked for widgets` | 3건 | 에이전트는 사용자 저장소 잠금 해제 전에 시작하는데, 위젯 호스트는 그 전에 시작할 수 없다. 에이전트는 다시 시도하지 않아 그 부팅 내내 위젯이 그려지지 않았고, 연결 때 읽지 못한 목록을 빈 목록으로 보내 호스트가 배치한 위젯을 지울 수 있었다. | 고침: 시작이 거절되면 1초마다 다시 시도하고(경고는 한 번), 시작하기 전에는 위젯 목록을 보내지 않는다. |
| `W auditd`, `kauditd hold queue overflow` | 705줄, 손실 1,058건 | 커널 명령줄의 `audit=1`. 커널이 iptables 변경(`NETFILTER_CFG`), BPF 프로그램 적재(`BPF`), 각 거절의 `SYSCALL`, `PROCTITLE`, `EOE` 기록까지 남겼고, logd가 뜨기 전에 대기열(64)이 넘쳤다. | 고침: `audit=1`을 뺀다. 안드로이드 기기도 주지 않는다. SELinux 거절은 그대로 logd의 auditd로 간다. |
| `avc: denied { write } kdevtmpfs` | 부팅당 70여 건 | 커널의 devtmpfs 스레드가 정책 적재 뒤 찾은 장치마다 노드를 만들려 했다. 안드로이드는 이 devtmpfs를 올리지 않는다(`/dev`는 init의 tmpfs, 노드는 ueventd). | 고침: 거절은 두고 기록만 하지 않는다(`sepolicy/kernel.cil`의 `dontaudit`). |
| `avc: denied { set }` `ro.debuggable`, `ro.secure`, `ro.adb.secure`, `ro.force.debuggable`, `sys.use_memfd` | 부팅당 10건 | `edit_props`가 이 값을 vendor와 odm의 build.prop에도 썼다. init은 두 파일을 vendor_init으로 읽고, vendor_init은 이 속성을 쓸 수 없다. 값은 system build.prop에서 이미 들어갔다. | 고침: vendor와 odm build.prop에는 쓰지 않고, 있던 줄도 지운다. `check-image.py`가 확인한다. |
| `W iptables-restor` | 123줄 | netd의 iptables 적재를 `audit=1`이 감사 기록으로 남긴 것. | 고침: `audit=1` 제거로 사라진다. |
| `W PackageManager` | 253줄 | 대부분 APEX 패키지(`com.android.vndk.v*`, `com.google.cf.*`)의 "Skipping preparing app data"와 첫 부팅의 "Missing permission state". | 무해. AOSP 기본 동작이다. |
| `W Zygote: Class not found for preloading` | 150줄 | 프레임워크의 preloaded-classes 목록이 R8 합성 클래스 이름과 맞지 않는다. | 무해. AOSP 빌드 그대로이고 기능에 영향이 없다. |
| 나머지 거절(`discard_max_bytes`, `storaged` sysfs, `init_dev_config`, 센서 HAL memfd, `crash_dump` keystore) | 각 1~4건 | Cuttlefish 장치 스크립트와 AOSP의 알려진 거절(`bug=` 표시). | 그대로 둔다. 반복되지 않고 기능에 영향이 없다. |

### 낡은 패키지 상태

- **무엇이었나**: 매니페스트의 `android.view.im` 메타데이터는 `0x7f030001`(`res/rz.xml`, `<input-method>`)을 가리키고 APK 자체는 맞다. 그런데 system_server는 그 자원을 `<input-method>`가 아니라고 읽었다. 같은 부팅에 `Checksum mismatch for dex DsaAgent.apk`도 있다.
- **원인**: 이미지의 지문이 AOSP 빌드의 것(`.../15581820:user/release-keys`) 그대로라, DSA가 이미지를 새로 만들어도 바뀌지 않는다. PackageManager는 파티션 지문의 요약(`PackagePartitions.FINGERPRINT`)이 바뀔 때만 업그레이드로 보고 파싱 캐시를 버리고, 다시 컴파일하고, 새 권한을 준다. 그래서 사용자 데이터에 남은 이전 에이전트의 파싱 결과를 썼다. 이전 에이전트에서는 `0x7f030000`이 입력기 XML이었고, 접근성 서비스가 들어온 지금은 그 번호가 접근성 XML이다.
- **고친 것**: `make-image.py`가 이미지 내용(DSA가 넣는 파일과 `dsa/guest/image/`의 파일)의 요약으로 `dsa<12자리>` 태그를 만들어, 모든 build.prop의 `ro.*build.version.incremental`과 `ro.*build.fingerprint`의 incremental 부분에 붙인다. 모든 파티션에 같은 태그가 붙어 서로 같다. 새 이미지의 첫 부팅은 OTA 뒤처럼 앱을 다시 컴파일하므로 조금 길어진다.

**실제 PC에서 확인할 것**: 새 이미지로 부팅한 뒤 `getprop ro.build.fingerprint`에 `.dsa`가 붙는지, 로그에 `Unable to load input method`가 없고 `ime list -s`에 `io.github.thisisthepy.dsa.agent/.platform.HostInputMethod`가 있는지, 호스트에서 한글을 입력할 수 있는지, `DsaAgent`의 권한 거절이 없는지. `kauditd hold queue overflow`, `type=1325`, `type=1334`, `kdevtmpfs` 거절, `vendor_init`의 `{ set }` 거절이 사라졌는지.

## 클릭 지연과 게스트 처리기 성능 (FR-5)

**확인 대상**: develop dcbb771이 설치된 소유자 PC(Intel Arc, Settings 앱, 20 ms 클릭 15회, 1픽셀 임계값의 연속 화면 캡처, `scripts/input-trace.py`로 합친 추적). 이미지 16.0.0-15581820-7의 `signed-target_files.zip`. AOSP ART Service의 `ArtManagerLocal.getDefaultPackages`.

**실측**

- 호스트: `app.pointer`에서 `app.present`까지 13~25 ms, present에서 표시까지 한 번의 새로 고침 안(`app.shown exact=true`가 대부분).
- 클릭에서 첫 화면 변화까지 p50 252 ms, p90 302 ms, 최대 488 ms(11회). 첫 변화는 언제나 새 화면 전체(300x80 캡처에서 약 23,000픽셀)였고, 누름 표시나 리플은 한 번도 잡히지 않았다.
- 누름과 뗌 직후 앱 프레임 2~3개(순번이 오른다)에는 보이는 변화가 없고, 그 뒤 131~351 ms 동안 앱 프레임이 없다. 그동안 메인 스레드는 `SubSettings`를 시작한다(`Displayed SubSettings +106..+326ms`).
- 서비스 로그: 부팅 직후 `power: running Android's processors frugally`가 한 번 나오고, 12:14~12:16 UTC의 클릭 동안 `full speed` 줄이 없다.

**찾은 것**

1. **로그만으로는 클릭 중 성능을 알 수 없었다.** `guest_performance::follow`는 성능마다 VM당 처음 한 번만 로그를 남겼다. 그래서 `full speed` 줄이 없다는 것은 부스트가 오지 않았다는 증거가 못 된다. 다만 부스트가 왔더라도, 부스트가 끝나면 frugal로 돌아갔다.
2. **창이 보이는 동안에도 frugal이 될 수 있었다.** 정책은 `LOW_POWER`, `DEVICE_IDLE`, `DISPLAY_INACTIVE` 중 하나가 켜져 있고 성능 모드나 부스트가 없으면 frugal(EcoQoS, 낮은 우선순위)이었다. 호스트가 셸이라 게스트의 기본 디스플레이는 사용자가 보는 화면이 아니며, 이 모드들은 작업 창이 보이는 것과 무관하게 켜져 있을 수 있다. 실측의 "부팅 직후 frugal, 그 뒤 변화 없음"과 맞는다.
3. **호스트는 클릭을 Android보다 먼저 안다.** 게스트의 `INTERACTION` 부스트는 입력이 게스트에 닿고, 입력 디스패처와 전원 관리자를 거친 뒤 제어 채널로 돌아온다. 그동안 vCPU는 frugal 상태로 입력을 처리한다.
4. **Settings는 컴파일되지 않은 채로 돈다.** 이미지의 Settings odex/vdex는 `SYSTEM_OTHER/system_ext/priv-app/Settings/oat/x86_64/`에만 있고, DSA 디스크는 system_other를 싣지 않는다. 게다가 `make-image.py`가 블루투스 때문에 `Settings.apk`의 dex를 고치므로, 그 odex를 실어도 dex 체크섬이 맞지 않는다. APK 안에는 기준 프로파일(`assets/dexopt/baseline.prof`)이 없다. 첫 부팅 dexopt는 모든 패키지를 `pm.dexopt.first-boot=verify`로 처리하므로 Settings는 검사만 되고 인터프리터와 JIT로 돈다. 이것은 앞 절의 `CompilerFilter=verify` 관찰의 원인이다.
5. **vCPU와 cgroup**: 기본 vCPU는 4개(`host_config.rs`)다. top-app cpuset과 uclamp는 앞 절의 커널 패치(cgroup v1 쓰기 예외) 뒤로 다시 적용된다. 이번 빌드의 게스트에서 `/dev/cpuset/top-app/cpus`는 확인하지 않았다.
6. **누름 프레임이 비어 보이는 이유**: 앞 절의 2대로 패턴 리플은 `setPressed` 뒤 33 ms에 알파 5%, 반지름 0.7%, 67 ms에 25%, 3.2%다. 누름과 뗌 직후의 2~3프레임은 이 구간에 들어가므로, 리플은 클릭 지점의 몇 픽셀에 거의 투명하게 그려진다. 그다음 프레임들은 메인 스레드가 액티비티를 시작하는 동안 나오지 않는다. 리플 진행이 메인 스레드의 애니메이터에 묶여 있다는 뜻이다(추론, 게스트에서 확인하지 않음). DSA의 hwcomposer와 호스트가 레이어를 버리거나 합친 흔적은 없다: 프레임 순번이 오르고 호스트가 present를 했다.

**고친 것**

- 작업 창이 하나라도 보이면 frugal로 가지 않는다(`PowerHints::windows_shown`). frugal은 창이 없고 게스트가 frugal 모드를 말할 때만이다.
- 호스트가 누름, 뗌, 스크롤, 키를 게스트로 보낼 때 그 자리에서 1.5초 부스트를 건다(`Session::pointer`, `Session::key`가 `GuestPower::HostInput`을 낸다). 감시 스레드는 채널에서 깨어나 바로 적용하므로 폴링이 없다. 게스트의 `LAUNCH` 모드와 `INTERACTION` 부스트도 같은 경로로 바로 적용된다.
- 성능이 바뀔 때마다 UTC 시각, 원인, 받은 뒤 적용까지 걸린 시간을 로그에 남긴다.

**하지 못한 것과 이유**

- **이미지 빌드에서 Settings 컴파일**: 고친 dex로 odex를 만들려면 호스트용 `dex2oat`가 필요하다. 이 프로젝트가 받는 `otatools.zip`과 target_files에는 없고, ART 호스트 도구를 새로 받거나 빌드하는 것은 소유자에게 먼저 물어야 하는 새 도구다. 첫 부팅의 `pm.dexopt.first-boot`를 `speed`로 올리면 101개 APK(312 MiB)를 모두 첫 부팅에 컴파일하고, `speed-profile`은 프로파일이 없는 Settings에는 `verify`와 같다.
- **누름 리플을 앞당기는 것**: 리플의 진입 곡선은 프레임워크의 컴파일 시점 상수라 이미지 오버레이로 바꿀 수 없다.

**제안 (SPEC은 바꾸지 않았다)**

1. ART 호스트 도구(`dex2oat64`, 부트 이미지 포함)를 `.scratch/`로 받는 단계를 `fetch.sh`에 더하고, 이미지 빌드에서 고친 Settings를 `speed`로 컴파일해 `oat/`를 같이 싣는다. 비용: 이미지 빌드 도구 하나와 수 MB. 얻는 것: 첫 실행부터 컴파일된 Settings. 소유자의 도구 승인이 필요하다.
2. 대안으로, 에이전트가 부팅 완료 뒤 한 번 시스템 서버에 Settings의 `speed` dexopt를 요청하는 vendor 서비스를 둔다. `cmd package compile`은 root나 shell만 부를 수 있으므로 별도 SELinux 도메인과 init 서비스가 필요하다.
3. 누름 표시는 FR-5의 수용 기준을 "클릭 뒤 첫 시각 변화"로 볼지 "새 화면"으로 볼지를 소유자가 정해야 한다. 리플은 Android가 의도적으로 처음 수십 ms 동안 거의 투명하게 그린다.

**실제 PC에서 확인할 것**

- 창을 연 뒤 서비스 로그에 `power: <UTC> running Android's processors as any program (..., a window shown; took N us)`가 나오고, frugal은 창을 모두 닫은 뒤에만 나오는지.
- 클릭마다 `power: <UTC> running Android's processors at full speed (the user's input, ...; took N us)`가 누름 시각(`app.pointer`)과 1 ms 안에 나오고, 약 1.5초 뒤 `as any program`으로 돌아오는지.
- 같은 15회 클릭에서 첫 화면 변화의 p50과 p90, `Displayed SubSettings`의 시간이 줄었는지.

## 뒤로 버튼의 호버 표시가 왼쪽으로 어긋나 보이는 문제 (FR-5)

**확인 대상**: 소유자 보고(Windows 11, 2880x1800 모니터 200%, Intel Arc, develop dcbb771). Settings 창의 Network & internet에서 툴바의 뒤로 화살표 위에 마우스를 올리면 호버 표시가 실제 버튼보다 조금 왼쪽에 보인다. 입력 좌표가 어긋났다는 가설(dp, DPI, 창 테두리)을 포인터 경로 전체를 읽어 검증했다. 같은 빌드에서 클릭 지연을 잴 때 찍은 `SetWindowPos(300, 150, 900, 1100)` 창 캡처(`.scratch/test-dcbb771/touch1/opened-network.png`)를 픽셀 단위로 읽었다.

**경로 (코드를 읽은 결과)**

1. **Win32 메시지**: `dsa-app-window`의 창 스레드는 창을 만들기 전에 `PER_MONITOR_AWARE_V2`를 켠다(`app_window/window.rs`). `WM_MOUSEMOVE`와 버튼 메시지의 `lParam`은 클라이언트 좌표의 실제 픽셀이고, 휠과 `WM_POINTER*`는 화면 좌표를 `ScreenToClient`로 바꾼다(`app_window/pointer.rs`). 창 테두리, DWM의 보이지 않는 크기 조절 테두리, 캡션은 클라이언트 밖이라 매핑에 들어오지 않는다. 창 직사각형(`GetWindowRect`)을 쓰는 곳은 포인터 경로에 없다.
2. **호스트 매핑**: `WindowGeometry::to_guest`는 클라이언트 좌표에 `작업 크기 / GetClientRect 크기`를 곱한다. 창의 클라이언트는 작업 크기와 같게 맞춰지므로(`apply_size`, 게스트 픽셀 하나가 창 픽셀 하나) 정상 상태의 비율은 정확히 1이다. 호버(`MouseMove`)와 클릭(`MouseButton`)은 같은 `message_point`와 같은 `to_guest`를 지난다.
3. **에이전트 주입**: `PointerInput`은 호버와 누름 모두 `bounds.left + x`, `bounds.top + y`에 `SOURCE_MOUSE`로 주입한다. `bounds`는 에이전트가 호스트에 알린 작업 경계이고, hwcomposer도 같은 `TaskUpdated`로 작업 경계를 받아 레이어를 그 원점 기준으로 합성한다(`compose_request.cpp`의 `relativeTo`). 입력과 화면의 원점이 같은 값에서 나온다.
4. **화면 쪽**: 각 프레임은 대상 버퍼의 왼쪽 위 작업 크기 영역을 채우고(gfxstream `CompositorVk`는 대상 이미지 크기로 정규화한다), 호스트는 `SetSourceSize`와 비주얼 배율(`visual_scale`)로 그 영역을 클라이언트 전체에 맞춘다. 자르기나 오프셋은 없다.

**실측 (캡처의 픽셀)**

- 카드의 왼쪽 끝은 x=45, 오른쪽 끝은 x=855다. 보이는 창 테두리는 12와 888이므로 양쪽 여백이 33픽셀로 같다. 화면이 가로로 밀려 그려지지 않는다.
- 뒤로 버튼의 원형 배경은 x 61~140, y 74~153(중심 100.5, 113.5)이고, 화살표는 x 85~116, y 98~128(중심 100.5, 113)이다. 원과 화살표의 중심이 같다.

**찾은 것**

1. **호스트, 프로토콜, 에이전트의 포인터 경로에는 일정한 오프셋도 비율 오차도 없다.** 정상 상태에서 클라이언트 픽셀 (x, y)는 작업 픽셀 (x, y)에 정확히 닿는다. 호버와 클릭은 같은 변환을 지나므로 서로 다를 수 없다.
2. **호버 표시의 위치로는 입력 오프셋을 알 수 없다.** 호버 상태는 포인터 아래의 뷰가 자기 경계에 그린다. 입력이 몇 픽셀 어긋나면 표시가 켜지는 커서 위치가 달라질 뿐, 표시가 그려지는 자리는 그대로다. 그러므로 "표시가 버튼보다 왼쪽에 그려진다"는 관찰은 입력 경로가 아니라 앱이 그린 것이다.
3. **(아래 "재조사"가 대체한다.) 남은 후보는 Settings의 그리기다(추론, 게스트에서 확인하지 않음).** Android 16 Settings의 툴바 뒤로 버튼은 원형 배경이 따로 있고, 호버 상태 레이어는 버튼 뷰(최소 56dp 폭) 전체나 리플의 핫스팟 영역에 그려진다. 둘의 중심이 다르면 휴대폰에서 마우스를 써도 같은 모습이 된다. 확인하려면 게스트에서 `adb shell uiautomator dump`나 레이아웃 검사기로 뒤로 버튼 `ImageButton`의 경계와 원형 배경의 경계를 비교한다.
4. **늘어난 프레임에서의 작은 편향**: 크기 조절 중 게스트가 새 크기를 그리기 전에는 이전 프레임이 늘어나 보이고, 매핑은 같은 비율을 따른다. 매핑은 픽셀 중심이 아닌 픽셀 인덱스를 비율로 곱하므로 늘린 비율 r에서 최대 r/2 게스트 픽셀만큼 왼쪽 위로 치우친다. 1:1인 정상 상태에서는 0이고, 한 픽셀 미만이라 보고된 증상의 원인이 아니다.

**고친 것**

- 코드 결함을 찾지 못했으므로 동작은 바꾸지 않았다. 대신 실제 기하로 회귀를 막는 테스트를 더했다. `fr5_at_200_percent_every_client_pixel_lands_on_the_same_task_pixel`(200%, 869x1031처럼 320 dpi에서 정수 dp가 아닌 크기의 모든 클라이언트 픽셀), `fr5_at_200_percent_a_hover_and_a_click_on_the_back_button_land_on_the_same_point`, `fr5_a_frame_stretched_by_a_non_integer_ratio_has_no_offset_that_grows_across_it`(호스트), `fr5_a_hover_and_a_click_at_one_point_reach_the_same_display_point`(에이전트).

**실제 PC에서 확인할 것**

- 뒤로 버튼 위에서 커서를 천천히 왼쪽에서 오른쪽으로 옮기며 호버 표시가 켜지는 x와 꺼지는 x를 적는다. 그 구간이 화살표 중심에 대해 좌우 대칭이면 입력은 맞고, 차이는 앱의 그리기다.
- 게스트에서 `adb shell settings put system pointer_location 1`로 포인터 위치 표시를 켠다. 이 표시는 시스템 서버가 그리는 오버레이라 SystemUI가 없어도 나온다. 주입된 호버의 십자선이 Windows 커서 끝과 겹치면 입력은 맞다. 끝나면 `0`으로 끈다.

### 재조사: 원인은 SettingsLib 뒤로 아이콘의 비대칭 배치다 (FR-4, FR-5)

소유자는 "앱이 그린 것이라 우리 문제가 아니다"라는 결론을 받아들이지 않았다. 호버 표시와 클릭 리플이 모두 그려진 화살표보다 왼쪽에 있고, dp나 밀도 문제를 의심했다. 이 절은 그 가설을 숫자로 검증하고 원인을 고친 기록이다.

**실측 (PC, Android 16 x86_64 게스트, Settings > 네트워크 및 인터넷, 디스플레이 2의 freeform 작업)**

- 작업 경계 `Rect(1166, 953 - 1989, 2416)` = 823x1463, 창 클라이언트도 823x1463(1:1).
- `dumpsys activity`: 전역 구성은 2880x2880 디스플레이에서 `sw2163dp 213dpi`, 작업의 재정의 구성은 `sw412dp w412dp h732dp 320dpi`(호스트가 `WindowContainerTransaction.setDensityDpi`로 작업마다 밀도를 준다).
- uiautomator(작업 좌표): `action_bar`는 x 16..823, 내비게이션 `ImageButton`은 x 16..128, y 0..112(112px = 320 dpi의 56dp). 목록 글자는 노드 좌표 그대로 그려진다("인터넷" 노드 x=168, 클라이언트 x 168). 전체 이동은 없다.
- 스크린샷(클라이언트 좌표): 뒤로 버튼의 원형 배경은 x 47..127(80px, 중심 87), 화살표 중심도 87이다. 뷰의 중심은 72이고, 호버 레이어와 리플은 72 둘레에 그려진다. 차이는 약 15px이다.

**SettingsLib 소스 (frameworks/base android16-release)**

- `CollapsingToolbarBaseActivity/res/layout-v36/settingslib_expressive_collapsing_toolbar_content_layout.xml`: 툴바는 프레임워크 `Toolbar`이고 `layout_marginStart="@dimen/settingslib_expressive_space_extrasmall4"`(8dp)를 둔다. uiautomator의 x=16(320 dpi의 8dp)과 맞다.
- `CollapsingToolbarDelegate.java`: `actionBar.setHomeAsUpIndicator(R.drawable.settingslib_expressive_icon_back)`.
- `CollapsingToolbarBaseActivity/res/drawable-v36/settingslib_expressive_icon_back.xml`: `layer-list`다. 첫 항목은 `android:start="16dp"`에 40x40dp 원, 둘째 항목은 `android:start="16dp"`, `gravity="center"`인 16dp 화살표다. 끝 쪽 인셋은 없다. 그래서 그림의 고유 폭은 56dp이고, 원은 그림 안에서 16..56dp, 중심은 36dp다. 그림의 중심(28dp)보다 8dp 오른쪽이다.
- 내비게이션 버튼은 프레임워크 `Toolbar`의 `ImageButton`이다(`Widget.Material.Toolbar.Button.Navigation`: 최소 폭 56dp, 배경 `?selectableItemBackgroundBorderless`). 경계 없는 리플과 호버 상태 레이어는 뷰의 중심 둘레에 그려진다.

**숫자 대조**

- 320 dpi에서 원은 버튼 x 16에서 16dp(32px) 들어간 48..128, 중심 88이다. 측정값 47..127, 중심 87과 1px 안에서 맞는다. 원 폭 80px = 40dp도 320 dpi다.
- 리플 중심은 16 + 56px = 72다. 측정값 72와 맞는다.
- 두 중심의 차이는 8dp = 320 dpi의 16px이다(측정 15px, 픽셀 경계 반올림). 213 dpi로 풀었다면 원 폭은 53px, 차이는 10.7px이어야 한다. 240 dpi라면 60px과 12px이다. 측정과 맞는 것은 320 dpi 하나뿐이다.
- 따라서 원, 화살표, 버튼, 리플은 모두 작업의 320 dpi로 해석되어 있다. 전역 213 dpi로 풀린 자원도, 밀도가 섞인 인셋도 없다. 어긋남은 아이콘 자체가 원을 버튼 중심에서 8dp 오른쪽에 그리기 때문이고, 밀도와 무관하게 모든 밀도에서 같은 비율로 생긴다. 휴대폰에서는 터치 리플이 손가락 아래에서 퍼지고 호버가 없어 눈에 덜 띌 뿐이다.

**전역 밀도와 작업 밀도의 불일치에 대한 판단**

- 디스플레이 밀도(213)와 작업 재정의(320)의 차이는 이 증상의 원인이 아니다. 위 숫자에 213 dpi의 흔적이 없다.
- 앱 프로세스의 구성은 그 프로세스의 활동이 속한 작업의 구성을 따른다(`WindowProcessController`가 활동의 구성에 등록된다). 그래서 `Application` 컨텍스트의 자원도 보통 320 dpi로 풀린다. 한 프로세스가 밀도가 다른 두 창에 활동을 두는 경우만 예외가 될 수 있다.
- 디스플레이 밀도를 `wm density`로 맞추는 방식으로 바꾸지 않는다. 한 게스트 디스플레이에 여러 호스트 모니터의 창이 함께 있고, 창마다 자기 모니터의 밀도가 필요하다. 이것은 프레임워크의 데스크톱 창 모드가 쓰는 작업별 밀도와 같은 방식이다. 디스플레이 하나의 밀도로는 모니터마다 다른 배율을 줄 수 없다.
- 다른 앱에서 같은 불일치가 보이는지는 이 조사에서 PC로 확인하지 않았다(백그라운드 작업이라 기기를 쓰지 않는다). 확인 방법: 앱 창 하나에서 `adb shell dumpsys activity activities`의 작업 구성 dpi와, 그 앱 프로세스의 `adb shell dumpsys activity processes`에 나온 구성 dpi가 같은지 본다.

**고친 것**

- 이미지에 Settings용 정적 오버레이 `/vendor/overlay/DsaSettingsOverlay.apk`(`io.github.thisisthepy.dsa.overlay.settings`, 대상 `com.android.settings`)를 더했다. `settingslib_expressive_icon_back`을 원과 화살표 양쪽에 8dp씩 둔 그림으로 바꾼다. 고유 폭은 그대로 56dp라 버튼과 제목의 자리는 변하지 않고, 원의 중심이 버튼의 중심에 온다. 호버와 리플이 원과 같은 중심에 그려진다. 원은 휴대폰 디자인보다 8dp 왼쪽(창 끝에서 24dp가 아닌 16dp)에 놓인다.
- 색은 SettingsLib의 v34 값과 같은 `system_surface_container_highest_light/dark`, `system_on_surface_variant_light/dark`를 `drawable`과 `drawable-night`로 나눠 쓴다. 오버레이는 프레임워크 오버레이처럼 aapt2로 이미지의 framework-res에 맞춰 만들고 플랫폼 키로 서명한다.
- `check-image.py`는 이 오버레이가 없는 이미지를 거부한다. 테스트: `test_fr5_settings_back_button_circle_is_centred_on_the_button_its_hover_is_drawn_around`, `test_fr5_the_settings_overlay_is_built_against_the_images_own_framework`, `test_fr5_check_image_rejects_an_image_without_them`.

**PC에서 확인할 것**

- 새 이미지에서 `adb shell cmd overlay list com.android.settings`에 `[x] io.github.thisisthepy.dsa.overlay.settings`가 보이는지 본다.
- 같은 화면에서 원형 배경이 x 32..112(중심 72)에 그려지고, 호버와 리플의 중심이 원의 중심과 같은지 스크린샷으로 본다.

## R7. 앱 하나를 연 비용을 Electron 앱 하나 수준으로 (NFR-1, NFR-2)

소유자 목표: "안드로이드 앱 하나를 연 비용이 Electron 앱 하나를 연 비용과 비슷해야 한다." 이를 위해 프레임워크, system_server, zygote, ART 설정, init을 고쳐도 된다고 했다. 이 절은 공개 자료와 지금까지의 실측을 대조한 조사다. 절감량은 모두 추정치이고, 하드웨어에서 새로 측정하지 않았다.

### 지금의 실측 (Settings 하나가 열린 `Active`)

| 항목 | MiB |
| --- | --- |
| 호스트 합계 | 약 826 |
| VM 상주 (`vmmem`) | 670 |
| 창 관리자 (`dsa-wm`) | 119 |
| 앱 창 실행 파일 | 38 |
| 게스트 PSS: system_server | 131 |
| 게스트 PSS: Settings | 101 |
| 게스트 PSS: 에이전트 | 46 |
| 게스트 PSS: 나머지 시스템 프로세스 | 약 110 |
| 커널과 기타 | 336 |
| 페이지 캐시 | 276 |

프레임워크를 고치지 않을 때의 하한은 대기 약 350-400 MiB로 추정한다. 코덱 지연 적재, 창 관리자 GPU 해제, 커널 메모리 정리, Cuttlefish 전용 서비스 제거, 고정 RAM 상한 제거, 마지막 창을 닫으면 앱 종료는 다른 작업이 진행 중이라 여기서 다루지 않는다.

### 1. Electron 앱 하나의 비용

측정 방법을 밝힌 공개 수치는 적다. 찾은 것은 다음과 같다.

| 대상 | 대기 메모리 | 출처와 성격 |
| --- | --- | --- |
| 최소 Electron 앱 (Windows) | 약 120 MB | levminer.com, 2022년 작성자 실측 |
| 최소 Electron 앱 (Ubuntu) | USS 118 MB, PSS 207 MB | tauri-apps/tauri 이슈 #5889의 측정 |
| Chromium 기본 비용 | 120-200 MB | dev.to 글, 추정 |
| 메모 앱 수준 Electron 앱 | 약 281 MB | tech-insider.org 비교 글 |
| 일반 Electron 앱 범위 | 150-400 MB | pkgpulse.com 비교 글 |
| Discord | 백그라운드 50 MB부터, 사용 중 300-600 MB | itgeared.com |
| VS Code, Slack | 공개 실측을 찾지 못했다 | 확장과 워크스페이스에 따라 크게 달라진다 |

출처:
- https://www.levminer.com/blog/tauri-vs-electron
- https://github.com/tauri-apps/tauri/issues/5889
- https://dev.to/gerus_team/your-electron-app-is-a-lie-and-heres-the-memory-bill-483b
- https://tech-insider.org/tauri-vs-electron-2026/
- https://www.pkgpulse.com/guides/electron-vs-tauri-2026
- https://www.itgeared.com/how-much-ram-does-discord-use

정리: 최소 Electron 앱은 Windows에서 약 120-200 MB, 흔한 Electron 앱은 150-400 MB다. 그래서 "Electron 앱 하나 수준"을 두 숫자로 잡는다.

- 단기 목표: 단순한 앱 하나(Settings)를 연 `Active`에서 DSA 호스트 전체 메모리 400 MiB 이하. 흔한 Electron 앱 범위의 위쪽 끝이다.
- 최종 목표: 같은 조건에서 250 MiB 이하, 앱을 하나 더 열 때 늘어나는 몫 80 MiB 이하. 최소 Electron 앱과 같은 체급이다.

공개 수치의 질이 낮으므로, 같은 PC에서 최소 Electron 앱(고정 버전, 창 하나), VS Code, Discord를 띄워 10분 뒤 작업 관리자의 개인 작업 집합과 커밋 크기를 기록해 기준을 확정하기를 제안한다. `vmmem`은 게스트 메모리 전체가 개인 메모리이므로 비교는 개인 작업 집합끼리 한다.

### 2. 안드로이드의 기본 메모리는 어디로 가는가

| 구성 요소 | 일반적인 비용 | 줄이는 수단 |
| --- | --- | --- |
| 부트 이미지와 boot classpath (`boot.art`, `boot.oat`, 프레임워크 jar) | 파일 매핑 수십 MiB, 모든 Java 프로세스가 공유 | 미리 적재하는 클래스 축소 |
| zygote의 미리 적재한 클래스와 리소스 (`preloaded-classes`, 미리 적재한 drawable) | zygote64 PSS 수십 MiB, 자식과 공유 | 목록 축소. 앱 시작이 느려진다 |
| system_server | 100-200 MiB PSS. 서비스 약 100개, 각자 스레드와 Java 힙 | 서비스 끄기 (설정 또는 소스 수정) |
| ART 힙과 JIT 코드 캐시 | 프로세스마다 수 MiB에서 수십 MiB | `dalvik.vm.heap*`, JIT 캐시 상한, 프로파일 저장 끄기 |
| SurfaceFlinger | 수십 MiB, 그래픽 버퍼 별도 | DSA는 화면을 호스트가 그린다 |
| HAL 프로세스 (vendor) | 하나당 2-10 MiB | 쓰지 않는 HAL 제거 |
| Java 시스템 앱 (PermissionController, MediaProvider, ExtServices, NetworkStack 등) | 하나당 20-60 MiB PSS | 지연 시작, 상주 해제, 제거 |
| 커널 (slab, 페이지 테이블, binder, 드라이버) | 수십에서 수백 MiB | 다른 작업이 진행 중 |

자료:
- AOSP `build/make/target/product/go_defaults_common.mk`: `ro.config.low_ram=true`, system_server를 `speed-profile`로 컴파일, eng 빌드가 아니면 Scudo 끄기, NetworkStack을 system_server 안에서 돌리기. https://android.googlesource.com/platform/build/+/38afe9570b/target/product/go_defaults_common.mk
- Android (Go edition) 개발자 문서: 최소 RAM은 Android 8.1-10에서 512 MB, 11-12에서 1 GB, 13에서 2 GB. 저사양 설정은 PIP, 화면 분할, 다중 디스플레이, 다른 앱 위에 그리기를 끈다. https://developer.android.com/guide/topics/androidgo
- ChromeOS ARC++ on Demand: Android 앱이 없으면 Android를 시작하지 않아 약 750 MB를 아낀다고 Google이 밝혔다. ARCVM은 virtio-balloon과 MGLRU로 메모리를 호스트와 나눈다. https://chromeos.dev/en/posts/improving-performance-with-new-arc-resource-management-features
- WSA와 Waydroid의 대기 메모리는 측정 방법을 밝힌 공개 수치를 찾지 못했다. Anbox와 Waydroid는 호스트 커널을 함께 써서 커널 몫이 따로 없으므로 비교 대상으로 맞지 않는다.

해석: 512 MB 기기에서 돌던 Android 8.1 Go가 보여 주듯, 안드로이드 자체는 300 MiB 안쪽에서 돌 수 있다. 다만 Go 구성은 기기 제약 때문에 기능을 끈 것이고, 그중 일부(다중 창, 다른 앱 위에 그리기)는 DSA의 자유형 창과 WSA 수준 호환성에 필요하다(R4의 `low_ram` 결정).

### 3. 선택지와 순위

절감량은 위 실측(게스트 PSS 합 약 390 MiB, 커널과 캐시 약 610 MiB)을 기준으로 한 추정이다. 호환성은 WSA에서 돌던 앱이 그대로 도는지로 본다.

| 순위 | 선택지 | 추정 절감 | 앱 호환성 | 노력과 위험 |
| --- | --- | --- | --- | --- |
| 1 | (a) 설정만: Go 계열 속성 일부(`low_ram`은 끈 채), 힙과 JIT 상한, 프로파일 저장 끄기, USAP 끄기, 캐시 프로세스 수 축소, 오버레이로 서비스 끄기 | 60-150 MiB | 거의 영향 없음. 힙 상한은 큰 앱의 GC를 늘린다 | 낮음. 지금의 오버레이와 `build.prop` 편집으로 된다 |
| 2 | (a) Java 시스템 앱 정리: 상주가 필요 없는 앱을 지연 시작으로, 쓰지 않는 앱 제거 | 40-120 MiB | 사진과 파일 접근에는 MediaProvider가 필요하다. 제거 대상 고르기가 관건이다 | 낮음에서 중간 |
| 3 | (c) system_server와 프레임워크를 소스에서 빌드: 쓰지 않는 서비스(텔레포니, 프린트, 음성 상호작용, 백업 등)를 시작하지 않는 패치, 미리 적재 목록 축소 | 60-120 MiB | 서비스가 없어 `getSystemService`가 null이면 죽는 앱이 있다. 빈 서비스를 남겨야 한다 | 높음. 아래 비용 참조 |
| 4 | (b) 이미지 빌드에서 바이너리 편집: `services.jar`의 dex에서 서비스 시작 호출을 바꾸기 | 30-80 MiB | 3과 같다 | 중간. 메서드 크기를 지키는 편집만 되고, 바뀐 jar는 system_server odex와 맞지 않아 기기에서 다시 컴파일된다. 버전마다 편집점을 다시 찾아야 한다 |
| 5 | (d) 앱 여럿이 한 ART 프로세스를 나눠 쓰기 | 추가 앱 하나당 10-30 MiB | 낮다. UID와 SELinux 앱 격리가 깨진다 | 매우 높음. 권하지 않는다 |
| 참고 | 커널과 페이지 캐시 (다른 작업이 진행 중) | 200-400 MiB | 영향 없음 | 진행 중 |

(c)의 비용:
- 필요한 것은 `frameworks/base`, `art`, `frameworks/native`지만 Soong은 트리 전체를 요구한다. AOSP 체크아웃은 100 GB 이상, 빌드 출력을 더하면 300 GB 안팎이다.
- 첫 빌드는 64코어 서버에서 1-2시간이다. GitHub 기본 러너(4코어, 빈 디스크 약 14 GB)는 디스크 때문에 안 된다. 큰 러너(유료)나 자체 호스팅 러너가 필요하고, ccache와 `out/` 보존으로 증분 빌드를 줄인다.
- 바뀐 모듈만 꺼내 공개 `target_files`의 같은 파일을 바꾸면 D18의 공개 빌드 재료 구조를 지킬 수 있다. 단, 같은 빌드 번호의 소스 태그로 빌드해야 boot classpath와 서명이 맞는다.
- INTENT 영향: D18의 "AOSP 전체를 빌드하지 않는다"를 바꿔야 한다. D5는 바뀌지 않는다. 커널, ART, 프레임워크는 그대로 게스트에 남고, 그 안에서 덜 시작할 뿐이다.

### 4. 권고와 단계별 계획

1. 1단계 (설정만): 순위 1, 2와 진행 중인 커널, 창 관리자 작업. 목표: Settings 하나를 연 `Active`에서 호스트 합계 500 MiB 이하.
2. 2단계 (바이너리 편집 시험): system_server 서비스 시작 목록을 줄이는 편집을 한 버전에서 시험하고, CTS 일부와 인기 앱 목록으로 호환성을 확인한다. 목표: 400 MiB 이하(단기 목표).
3. 3단계 (소유자 결정 뒤, 소스 빌드를 CI로): 자체 호스팅 러너에서 `services.jar`, `framework.jar`, 부트 이미지를 빌드해 공개 재료에 갈아 끼우고, 미리 적재 목록을 데스크톱 앱 기준으로 다시 만든다. 목표: 250 MiB 이하, 추가 앱 하나당 80 MiB 이하(최종 목표).
4. (d)는 하지 않는다. 앱 격리를 깨므로 호환성과 보안을 지킬 수 없다.

### 5. 소유자에게 제안하는 문구 (SPEC과 INTENT는 바꾸지 않았다)

NFR 제안 (새 항목, 가칭 "앱 하나의 메모리"):
- 목표: Google 서비스 계열이 없는 구성에서, 단순한 앱 하나(Settings)를 연 `Active` 상태로 10분 뒤 DSA 호스트 프로세스 전체(게스트 VM, 동반 서비스, 창 관리자, 앱 창)의 개인 작업 집합 합계가 400 MiB 이하다. 최종 목표는 250 MiB이고, 앱을 하나 더 열 때 늘어나는 몫은 80 MiB 이하다.
- 측정 방법: 같은 PC에서 최소 Electron 앱(고정 버전, 창 하나)의 같은 값을 함께 기록하고, 그 값과의 비율도 적는다.
- 비용: 앱 하나 기준 상한이 생겨 기능을 더할 때마다 메모리 회귀를 막아야 한다. 얻는 것: 소유자의 목표가 검증 가능한 숫자가 된다.

INTENT 제안:
- D18에 "선택한 프레임워크 모듈(`services.jar`, `framework.jar`, 부트 이미지)은 같은 빌드 번호의 소스 태그에서 DSA 패치로 빌드해 공개 빌드 재료의 해당 파일을 바꾼다"를 더한다. 비용: 자체 호스팅이나 큰 러너, 디스크 300 GB, 버전마다 패치 유지. 얻는 것: 설정만으로 닿지 않는 약 100 MiB.
- D8의 추정치(대기 500-800MB)를 위 목표로 바꾼다.
- D5는 그대로 둔다.

### 확인하지 못한 것

- Electron 기준값의 이 PC 실측.
- 위 절감량 전부. system_server의 서비스별 비용은 `dumpsys meminfo`로 나뉘지 않으므로, 서비스를 하나씩 끈 이미지로 차이를 재야 한다.
- WSA, Waydroid의 대기 메모리 공개 실측.

## R9. ARM 앱 번역 계층: 안드로이드의 네이티브 브리지와 오픈 소스 후보 (옛 PROJECT Q3, SPEC FR-25로 결정)

**기준.** 2026-11-05, 공개 자료와 소스 저장소를 읽었다. 이 조사에서 빌드하거나 실행하지 않았다. 게스트는 x86_64 전용이고 32비트 zygote가 없다.

### 안드로이드의 네이티브 브리지

- zygote는 `ro.dalvik.vm.native.bridge`가 비어 있지 않고 `0`이 아니면 그 이름의 라이브러리를 브리지로 쓴다(ART의 `-XX:NativeBridge`). 이름은 경로가 아니라 파일 이름이다(`NativeBridgeNameAcceptable`이 검사한다). 라이브러리는 기본 링커 이름 공간(`/system/lib64` 등)에서 찾는다. DSA는 영숫자, `.`, `_`, `-`로 된 `.so` 이름만 받는다.
- 브리지는 `NativeBridgeItf` 심볼로 `NativeBridgeCallbacks` 표를 내보낸다. AOSP `art/libnativebridge/include/nativebridge/native_bridge.h`(main)의 주석으로 보면, 버전이 오를 때마다 함수가 붙었다: 호환성 확인과 신호 처리(v2), 링커 이름 공간과 `unloadLibrary`(v3), 내보낸 이름 공간(v5, Android 10), `getTrampoline`을 대신하는 `getTrampolineWithJNICallType`(v7), `isNativeBridgeFunctionPointer`(v8). v4, v6과 `preZygoteFork`, `getTrampolineForFunctionPointer`가 붙은 버전은 주석에 없다. Android 16과 17이 받는 최고 버전은 그 가지의 헤더로 확인해야 한다. 브리지는 자기가 만든 버전을 알리고, 런타임은 그보다 새 함수를 부르지 않는다.
- 앱이 ARM 라이브러리만 담고 있으면, 패키지 관리자는 `ro.product.cpu.abilist`(앞이 우선)에 있는 ABI만 고른다. 목록에 `arm64-v8a`가 없으면 설치가 `INSTALL_FAILED_NO_MATCHING_ABIS`로 실패한다. 목록은 init이 부팅 때 파티션별 `ro.<파티션>.product.cpu.abilist{,32,64}`에서 만들고, 그 뒤에는 바꿀 수 없다(`ro.*`).
- 앱 프로세스는 `ro.dalvik.vm.isa.arm64=x86_64`로 ARM64 명령 집합이 x86_64 위에서 번역된다는 것을 안다.
- ARM 실행 파일(앱이 `exec`하는 것)은 `ro.enable.native.bridge.exec=1`과 binfmt_misc 처리기(`/proc/sys/fs/binfmt_misc/register`에 ELF 머리와 번역기 실행 파일을 등록)로 돈다.
- 번역기는 ARM64 게스트 라이브러리(`libc.so`, `libm.so` 같은 bionic, `/system/lib64/arm64/`)와 그 링커 구성, 그리고 호스트 라이브러리로 넘기는 프록시 라이브러리를 함께 필요로 한다.
- 32비트 ARM(`armeabi-v7a`)은 32비트 zygote(`app_process32`)가 있어야 한다. DSA 게스트는 64비트 전용이므로 `armeabi-v7a` 전용 앱은 번역 계층이 있어도 돌지 않는다.

### 다른 제품이 하는 일 (설명만, 코드는 가져오지 않는다)

| 제품 | 방식 | 라이선스 |
|---|---|---|
| WSA | Intel Bridge Technology(Houdini 계열). 이미지에 들어 있었다 | 독점 |
| ChromeOS ARCVM | Intel PC는 Houdini, AMD PC는 Google의 libndk_translation | 독점 |
| BlueStacks | 자체 번역기를 이미지에 넣는다 | 독점 |
| Android Emulator(Google APIs x86_64, Android 14-17) | `ro.dalvik.vm.native.bridge=libndk_translation.so`. Berberis를 바탕으로 한 닫힌 ARM64 백엔드 | 독점 |
| Waydroid | 이미지에는 없다. 별도 스크립트(GPL-3.0)가 사용자 PC에서 Houdini나 libndk_translation을 받아 시스템 오버레이에 넣고 속성을 고친다 | 번역기는 독점 |
| Anbox(옛 오픈 소스판) | ARM 번역 없음 | |

공통점은 둘이다. 번역기가 모두 독점이고, 속성과 라이브러리를 부팅 전에 이미지(또는 오버레이)에 넣는다. Waydroid의 방식, 곧 사용자가 가져온 번역기를 시스템 위에 얹는 구조가 DSA의 플러그인 구조와 가장 가깝다.

### 오픈 소스 후보

| 후보 | 방향 | 라이선스 | Apache-2.0 옆 배포 | 안드로이드 앱 | 상태 |
|---|---|---|---|---|---|
| Berberis(AOSP `platform/frameworks/libs/binary_translation`) | riscv64 → x86_64 | Apache-2.0 | 된다 | riscv64 앱만. 저장소에 ARM 게스트가 없다 | Google이 유지. README는 CTS와 일부 앱이 돈다고 한다 |
| Digitalis(`github.com/DigitalisX64/digitalis`) | arm64 → x86_64 | Apache-2.0(Berberis 수정판) | 된다 | ARM64 앱 | 활발함(마지막 푸시 2026-10-30, 별 20개). `android16`과 `android17` 가지. 배포판 없음. 자체 보고: 해석기, 가벼운 JIT, 최적화 JIT, 프록시 라이브러리 21개, 호스트 테스트 3600개 이상, 예제 앱 159개 |
| FEX-Emu | x86/x86_64 → arm64 | MIT | 된다 | 방향이 반대다 | |
| box64, box86 | x86 → arm64, riscv64 | MIT | 된다 | 방향이 반대다 | |
| QEMU 사용자 모드 | arm64 → x86_64 | GPL-2.0 | 별도 실행 파일로는 되지만 브리지 라이브러리에 넣으면 GPL이 된다 | 프로세스 전체를 번역한다. 네이티브 브리지가 아니므로 ART 전체를 ARM으로 돌려야 하고, 느리고 ARM 시스템 이미지가 따로 필요하다 | |
| Darling | macOS 바이너리 → Linux | GPL-3.0 | | 명령 집합 번역이 아니다 | |
| libhoudini, libndk_translation | arm → x86 | 독점 | 안 된다 | | 배포 금지 |

Digitalis의 배포 묶음(`docker/build-digitalis.sh`)은 번역기(`libberberis_arm64.so`), `libberberis_exec_region.so`, 프록시 라이브러리, `berberis_program_runner_arm64`와 binfmt_misc 처리기, ARM64 게스트 라이브러리(`system/lib64/arm64/`), `app_process64`와 `linker64`의 ARM64판, `ld.config.arm64.txt`, binfmt_misc 규칙을 담는다. 속성은 `ro.dalvik.vm.native.bridge=libberberis_arm64.so`, `ro.dalvik.vm.isa.arm64=x86_64`, `ro.enable.native.bridge.exec=1`이다.

### 결정

1. **플러그인 구조를 먼저 둔다.** 번역기는 이미지와 별도인 묶음 하나(읽기 전용 erofs 이미지와 그 설명 파일)로 받는다. 게스트는 그 묶음이 사용자 디스크에 있고 설정이 켜져 있을 때만 부팅 때 속성을 정하고 파일을 시스템 위에 얹는다. 묶음이 없으면 이미지는 지금과 같다(`x86_64`만 알린다).
2. **기본 번역기로 Digitalis를 후보로 둔다.** 라이선스는 Apache-2.0이라 함께 배포할 수 있다. 다만 지금 기본으로 넣지는 못한다. 이유는 셋이다.
   - 빌드 비용: Berberis는 Soong 안에서만 빌드되고, Digitalis의 묶음은 AOSP 트리 전체(`repo sync` 수백 GB, 이미지 조립까지 한 `out/`)에서 나온다. GitHub 호스트 러너(디스크 약 14 GB, 작업 6시간)로는 못 한다. 큰 자체 호스트 러너가 있거나 Digitalis가 배포판을 내야 한다.
   - 버전: DSA 게스트는 Android 17이다. Digitalis는 `android17` 가지가 있지만 배포 묶음 문서는 Android 16 트리를 기준으로 한다. 번역기와 게스트 라이브러리는 같은 플랫폼에서 나와야 한다.
   - 검증: 호환성 수치는 자체 보고뿐이다. DSA에서 ARM64 전용 앱으로 실측해야 한다.
3. 저장소는 Digitalis를 받아 묶음을 만드는 스크립트(`dsa/guest/arm-translation/`)를 둔다. 받는 것은 `.scratch/` 아래로만 받고, 코드를 들여오지 않는다. 큰 PC에서 그 스크립트로 만든 묶음을 `dsa arm-translation install`로 넣어 시험할 수 있다.

### 대가

- 번역기를 시스템 위에 얹으려면 게스트 커널에 overlayfs와 loop 장치, binfmt_misc가 있어야 한다.
- 묶음은 사용자 디스크(`/data/vendor`)에 들어가므로 사용자마다 한 벌이다(수십에서 100여 MB).
- `ro.product.cpu.abilist`는 부팅 때만 정해지므로, 묶음을 넣거나 빼면 안드로이드를 다시 시작해야 한다.

### 확인하지 못한 것

- Digitalis 묶음이 Android 17 DSA 게스트에서 실제로 돌고, 어떤 앱이 도는지.
- 번역된 앱의 성능(시작 시간, 프레임 시간). 공개된 수치가 없다.
- 오버레이 위의 라이브러리를 앱 프로세스가 SELinux 거부 없이 읽는지. PC에서 `dmesg`로 확인한다.

## R10. ARM64 Windows 호스트: WSL의 arm64 부팅과 Hyper-V ARM64의 차이 (FR-27)

**기준.** 2026-11-05. WSL 소스 `microsoft/WSL` `master`(커밋 `8a5e541`)의 `src/windows/service/exe/WslCoreVm.cpp`, `src/windows/common/hcs_schema.h`, `src/windows/common/helpers.cpp`와 커널 저장소 `microsoft/WSL2-Linux-Kernel` 태그 `linux-msft-wsl-6.18.54.1`의 `Microsoft/config-wsl-arm64`, DSA 커널 패치 다섯 개를 읽었다. ARM64 PC에서 부팅해 보지는 않았다.

### WSL은 arm64 커널을 어떻게 부팅하는가

- **직접 부팅이 없다.** WSL은 x86_64에서 `Chipset.LinuxKernelDirect`(`KernelFilePath`, `InitRdPath`, `KernelCmdLine`)를 쓰고, ARM64에서는 주석대로 "Linux kernel direct boot is not yet supported on ARM64"라서 `Chipset.Uefi.BootThis`를 쓴다. 항목은 `DeviceType: "VmbFs"`, `VmbFsRootPath`(폴더), `DevicePath`(`\` + 커널 파일 이름), `OptionalData`(커널 명령줄) 넷이다. UEFI 펌웨어가 VMBus 파일 시스템으로 폴더를 읽어 커널의 EFI 스텁을 시작하고, 스텁은 `OptionalData`를 명령줄로 받는다.
- **initrd는 명령줄로 넘긴다.** WSL의 명령줄은 `initrd=\initrd.img`로 시작한다. EFI 스텁이 자기가 시작된 폴더에서 그 파일을 읽는다. 그래서 커널과 initrd가 한 폴더에 있어야 하고, WSL은 ARM64에서 둘을 임시 폴더에 복사한 뒤 그 폴더를 `VmbFsRootPath`로 준다.
- **콘솔.** x86_64는 `earlycon=uart8250,io,0x3f8,115200`과 `console=ttyS0,115200`, ARM64는 `earlycon=pl011,0xeffec000,115200`과 `console=ttyAMA0`이다. 두 아키텍처 모두 `Devices.ComPorts["0"]`에 named pipe를 연결한다. 디버거 포트는 x86_64가 `ttyS1`, ARM64가 `ttyAMA1`이다.
- **공통 매개변수.** `nr_cpus`, `hv_utils.timesync_implicit=1`, `printk.devkmsg=on`, `page_reporting.page_reporting_order`는 아키텍처와 상관없이 붙는다. 메모리 설정(`AllowOvercommit`, `EnableDeferredCommit`, cold hint, `HostingProcessNameSuffix`)도 같다. 성능 카운터(`EnablePerfmonPmu`)만 x86_64 전용이다. 중첩 가상화는 ARM64에서 지원되지 않을 수 있다고 WSL이 적어 둔다.

### Hyper-V ARM64가 커널에 요구하는 것

- `config-wsl-arm64`에는 `CONFIG_EFI=y`, `CONFIG_EFI_STUB=y`, `CONFIG_ACPI=y`(기계 설명은 장치 트리가 아니라 ACPI), `CONFIG_SERIAL_AMBA_PL011=y`와 그 콘솔, `CONFIG_HYPERV=y`, `CONFIG_HYPERV_VMBUS=y`, `CONFIG_HYPERV_TIMER=y`, `CONFIG_HYPERV_UTILS=y`, `CONFIG_HYPERV_STORAGE=y`, `CONFIG_HYPERV_NET=y`, `CONFIG_HYPERV_BALLOON=y`, `CONFIG_PAGE_REPORTING=y`, `CONFIG_HYPERV_VSOCKETS=y`, `CONFIG_ARM64_4K_PAGES=y`가 모두 있다. `CONFIG_ANDROID_BINDER_IPC`는 꺼져 있고 `CONFIG_PREEMPT`도 꺼져 있어, `android.config`가 x86_64와 같이 켠다.
- ARM64의 balloon 드라이버는 빈 페이지 보고만 하고 메모리 hot-add는 하지 않는다. DSA가 메모리를 돌려받는 길은 빈 페이지 보고이므로 잃는 것이 없다.
- 커널 이미지는 `bzImage`가 아니라 `arch/arm64/boot/Image`다. EFI 스텁이 들어 있으면 PE 이미지(`MZ`)이고 오프셋 56에 arm64 Image 표식 `ARM\x64`가 있다. CI가 이 둘을 확인한다.

### DSA 패치는 arm64에서 맞는가

| 패치 | 건드리는 곳 | arm64 |
|---|---|---|
| `vmbus-platform-device` | `drivers/hv/vmbus_drv.c`의 `vmbus_acpi_add` | 맞다. Hyper-V는 ARM64에서도 VMBus를 ACPI로 알리므로 같은 함수를 지난다. 바로 아래 ARM64 `_CCA` 처리 코드는 그대로 둔다 |
| `cmdline-partition-uuid` | `block/partitions/cmdline.c` | 맞다. 아키텍처와 무관하다 |
| `memfd-ashmem-shim` | `mm/` | 맞다. `CONFIG_COMPAT` 분기는 32비트 앱용이고 arm64에서도 그대로 컴파일된다 |
| `cgroup-v1-sys-nice` | `kernel/cgroup/cgroup-v1.c` | 맞다 |
| `wakeup-sources-virtual` | `drivers/base/power/wakeup_stats.c` | 맞다. ARM64의 VMBus 장치 경로도 호스트마다 바뀐다 |

`arch/x86` 아래를 건드리는 패치는 없고, 테스트가 이를 지킨다.

**x86 전용 가정 하나는 호스트 명령줄에 있었다.** ramoops 영역을 `memmap=1M$0x10000000`으로 잡는데, `memmap=`은 x86 매개변수이고 ARM64 VM의 메모리 배치는 펌웨어가 정하므로 256 MiB가 RAM이라는 보장이 없다. ARM64에서는 `reserve_mem=1M:4096:dsa_ramoops ramoops.mem_name=dsa_ramoops`로 이름으로 잡는다(커널 6.12부터). 나누는 크기는 x86_64와 같다.

### 결정

1. 커널은 같은 태그에서 `config-wsl-arm64` + `android.config` + `android-arm64.config`로 만든다. `android-arm64.config`는 위 부팅, VMBus, 빈 페이지 보고에 필요한 옵션을 이름으로 적어, 새 WSL 태그가 하나라도 빼면 빌드가 실패한다. CI는 `ubuntu-24.04-arm` 러너에서 직접 빌드하고, 다른 기계에서는 `aarch64-linux-gnu-`로 교차 컴파일한다. 산출물 이름은 `kernel-arm64`다.
2. 호스트는 빌드된 아키텍처(`target_arch`)로 게스트 아키텍처를 정한다. Hyper-V는 같은 아키텍처의 게스트만 돌린다. ARM64에서는 WSL처럼 `Uefi.BootThis`(`VmbFs`)로 부팅하고, 콘솔은 PL011, ramoops는 `reserve_mem=`이다. 나머지 문서(메모리, SCSI, hvsocket, `ComPorts`)는 같다.
3. **부팅마다 폴더 하나.** VM은 `VmbFsRootPath` 폴더 전체를 읽을 수 있다. 기계의 `tmp` 폴더에는 다른 사용자의 부팅 initrd(비밀이 든)가 있을 수 있으므로, 그 폴더를 그대로 주지 않는다. 부팅마다 `tmp\<고유 이름>\`을 만들어 커널 사본과 `initrd.img`만 넣고, VM 시작이 끝나면 지운다.

### 대가

- ARM64에서는 부팅마다 커널(수십 MB)을 복사한다. WSL도 같은 복사를 한다.
- ARM64 게스트는 arm64 전용 이미지가 따로 있어야 한다(이미지 작업은 별도).

### 확인하지 못한 것

- 실제 ARM64 PC(Snapdragon)에서 이 문서로 VM이 만들어지고 부팅하는지, 그리고 `HcsGrantVmAccess`가 폴더에 대해 VmbFs 읽기를 허락하는지.
- PL011 주소 `0xeffec000`이 모든 ARM64 Windows 빌드에서 같은지. WSL이 고정값으로 쓰므로 같다고 본다.
- `reserve_mem=`으로 잡은 ramoops가 Hyper-V ARM64에서 패닉 기록을 남기는지.
- ARM64에서 `EnableColdHint`와 fine-grained memory 설정이 받아들여지는지. WSL은 아키텍처를 가리지 않고 설정한다.
## R11. 디스크를 SCSI 탐색 순서가 아니라 고정된 정체로 찾기 (FR-1)

질문: 게스트 이미지는 시스템 디스크가 `sda`라고 가정했다(`blkdevparts=sda:...`). 호스트가 pstore 디스크처럼 디스크를 하나 더 붙이면 Hyper-V SCSI 탐색 순서에 따라 이름이 바뀌어 다른 디스크로 부팅하거나 부팅에 실패할 수 있는가. 그렇다면 어떻게 고치는가.

### 확인한 자료

| 자료 | 버전 |
|---|---|
| WSL 커널 `block/partitions/cmdline.c`, `check.h`, `efi.c`, `core.c` | `linux-msft-wsl-6.18.54.1` |
| AOSP `system/core/init` (`devices.cpp`, `block_dev_initializer.cpp`), `fs_mgr` | Android 16 / 17 |
| 이 저장소의 `make-image.py`, `fstab.dsa`, `*.rc`, `vm.rs` | `develop` `cf3e880` |

### 방법

`/dev/block/sd`, `/dev/sd`, `blkdevparts=` 를 저장소 전체에서 찾았고, 커널 명령줄 파티션 파서가 디스크를 고르는 코드를 읽었다. 하드웨어에서는 아직 확인하지 않았다.

### 찾은 것

1. `/dev/block/sdX`를 직접 쓰는 곳은 없었다. `fstab.dsa`의 `/metadata`, `/data`, `misc`와 부트 컨트롤 HAL이 쓰는 `misc`, 첫 단계 마운트가 쓰는 `vbmeta`, `boot`, `super`는 모두 `/dev/block/by-name/` 링크로 찾는다. 이 링크는 파티션 이름(uevent `PARTNAME`)으로 만들어지므로 디스크 순서와 무관하다.
2. 순서에 기대는 곳은 하나였다. 커널 명령줄의 `blkdevparts=sda:...`다. `cmdline_partition()`은 `state->disk->disk_name`, 곧 탐색 순서로 붙은 커널 이름으로 항목을 찾는다. pstore 디스크가 먼저 탐색되면 시스템 디스크의 파티션 범위와 이름이 pstore 디스크에 붙고, 시스템 디스크는 GPT 파서로 넘어간다. 이름이 엉뚱한 디스크에 붙으면 `by-name/super`가 다른 디스크를 가리킬 수 있다.
3. 호스트는 SCSI 위치를 고정한다(0번 시스템, 1번 데이터). 그러나 리눅스 storvsc가 디스크에 `sd` 이름을 주는 순서는 비동기 탐색이 끝나는 순서이고, 위치 번호를 따른다는 보장이 없다. 그래서 위치 고정만으로는 충분하지 않다.

### 결정

- 시스템 디스크의 GPT에 고정된 디스크 GUID(`SYSTEM_DISK_GUID`)를 `sgdisk --disk-guid`로 쓰고, 커널 명령줄은 `blkdevparts=<그 GUID>:...`로 디스크를 그 GUID로 이름 짓는다.
- 커널 패치(`cmdline-partition-uuid.patch`)를 넓힌다. 커널 이름으로 맞는 항목이 없으면 디스크의 GPT 헤더(LBA 1, 논리 블록 크기 기준)를 읽어 서명 `EFI PART`를 확인하고, 오프셋 56의 디스크 GUID를 `%pUl` 형식으로 바꿔 항목을 찾는다. 항목 이름 버퍼는 GUID가 들어가도록 37바이트로 늘린다. 기존 `sda:` 형식도 그대로 동작한다.
- 데이터 디스크(`misc`, `metadata`, `userdata`)는 지금처럼 자기 GPT의 파티션 이름으로 찾는다. 사용자마다 템플릿을 복사하므로 디스크 GUID가 같아도 상관없다. 시스템 디스크 GUID와만 다르면 된다.
- `check-image.py`는 커널 명령줄, 이미지 안의 `fstab.*`, `*.rc`, `*.sh`, `*.prop`, 램디스크의 마운트 표와 init 스크립트가 `/dev/block/sdX`, `/dev/sdX`, `blkdevparts=sdX:`를 쓰면 실패한다.

### 남은 위험과 확인할 것

- `androidboot.boot_devices=vmbus`는 VMBus 아래 모든 디스크의 파티션에 `by-name` 링크를 만든다. 다른 디스크가 `misc`, `super`, `userdata` 같은 같은 이름의 GPT 파티션을 가지면 링크가 충돌한다. pstore 디스크는 파티션 표가 없는 원시 디스크여야 한다.
- 하드웨어 확인(예정): pstore 디스크를 SCSI 0번, 1번, 2번에 각각 붙여 부팅하고, 콘솔 로그의 파티션 줄(`sdX: (vbmeta_a)(...)(super)`)이 시스템 디스크에 붙는지, `ls -l /dev/block/by-name/`이 같은 디스크를 가리키는지, `/data`가 마운트되는지 본다. 결과는 이 절에 기록한다.

## R14. Google의 ARM 번역기: SDK 저장소 목록과 에뮬레이터 이미지의 구조 (FR-25)

**기준.** 2026-11-07. Google SDK 저장소의 시스템 이미지 목록 `https://dl.google.com/android/repository/sys-img/google_apis/sys-img2-1.xml`부터 `sys-img2-5.xml`까지를 받아 읽었다(`sys-img2-6.xml`은 없다). Google APIs x86_64 이미지 두 개, `x86_64-36_r07.zip`(API 36, 1,895,447,397바이트, SHA-1 `c6bf44bdcd885bb902b4ba752d111a073ad7a817`)과 `x86_64-37.0_r08.zip`(API 37.0, 2,143,899,425바이트, SHA-1 `a266cfbcf4d6c769b166c0af4d68eff0e4f4a5e3`)을 `.scratch/google-ndk/`에 받아 목록의 해시와 맞는지 확인하고, 그 안의 `system.img`를 Python 스크립트(`.scratch/ndk-probe-*.py`)로 GPT, liblp 메타데이터, ext4 순서로 읽었다. 받은 파일은 저장소에 넣지 않았다. 게스트에 넣어 부팅해 보지는 않았다.

### 저장소 목록

- 목록은 스키마 버전마다 따로 있다(`sys-img2-1`부터 `-5`). API 36은 1부터, API 36.1과 37.0은 3부터 나온다. 같은 이미지를 가리키므로 가장 새 스키마부터 읽는다.
- 이미지 하나는 `<remotePackage path="system-images;android-36;google_apis;x86_64">`이다. `<type-details>` 안에 `<api-level>`(`36`, `36.1`, `37.0`, 확장판은 `36x`), `<extension-level>`, `<base-extension>`(확장판은 `false`), `<tag><id>`(`google_apis`, `google_apis_playstore`, `google_apis_ps16k` 등), `<abi>`와 `<abis>`, `<translatedAbis>arm64-v8a</translatedAbis>`가 있다. 그 밖에 `<revision><major>`, `<uses-license ref="android-sdk-license"/>`, `<channelRef ref="channel-0"/>`(0이 안정판, 나머지는 베타와 카나리), `<archives><archive><complete>`의 `<size>`, `<checksum type="sha1">`, `<url>`(목록과 같은 폴더의 파일 이름)이 있다.
- 해시는 SHA-1뿐이다. 크기와 함께 맞춰 본다. 목록은 HTTPS로 Google에서 받는다.
- x86_64 Google APIs 이미지의 약관은 `android-sdk-license`(Android SDK License Agreement)다. arm64 이미지는 `android-sdk-arm-dbt-license`라는 다른 약관을 쓴다. DSA는 x86_64 이미지만 받는다.
- 2026-11-07의 안정판은 API 36 r7, 36.1 r4, 37.0 r8이다. 36-ext18과 36-ext19는 확장판이다.

### 이미지의 구조

- zip 안에 `x86_64/system.img`(API 36은 4,415,553,536바이트, 37.0은 5,498,732,544바이트, deflate로 압축)가 있다. 4 GiB를 넘으므로 zip64다. `source.properties`의 `Pkg.Revision`은 목록의 리비전과 다를 수 있다(37.0 r8의 파일은 7이라고 쓴다). 그래서 버전은 목록에서 정한다.
- `system.img`는 디스크 전체다. GPT에 `vbmeta`(1 MiB부터)와 `super`(2 MiB부터) 두 파티션이 있다.
- `super`는 liblp 메타데이터(4096바이트 뒤의 기하 정보, 그 뒤 8192바이트에서 시작하는 메타데이터, 버전 10.0, 헤더 128바이트, 표의 SHA-256 확인)로 `system`, `system_dlkm`, `system_ext`, `product`, `vendor`를 담는다. `system`은 `super`의 1 MiB부터 선형 구간 하나이고, API 36은 1,049,964,544바이트, 37.0은 1,254,883,328바이트다.
- `system`은 ext4(블록 4 KiB, 64비트 기능 없음, 익스텐트, 공유 블록)다. 루트 아래 `system/` 폴더가 있는 system-as-root 구조다.
- 번역기 속성은 `system/build.prop`에 있다: `ro.dalvik.vm.native.bridge=libndk_translation.so`, `ro.dalvik.vm.isa.arm64=x86_64`, `ro.enable.native.bridge.exec=1`, `ro.system.product.cpu.abilist=x86_64,arm64-v8a`. 번역기 버전을 따로 적은 속성은 없다. 그래서 묶음 버전은 `ro.system.build.id`(36은 `BE2A.250530.026.F3`, 37.0은 `CE2A.260420.051.A3`), API 수준, 리비전으로 만든다.

### 번역기 파일

| 경로(`system/` 아래) | API 36 | API 37.0 |
|---|---|---|
| `lib64/libndk_translation.so` | 5,403,704바이트 | 8,743,696바이트 |
| `lib64/libndk_translation_proxy_*.so` | 21개(libEGL, libGLESv1_CM, libGLESv2, libGLESv3, libOpenMAXAL, libOpenSLES, libaaudio, libamidi, libandroid, libandroid_runtime, libbinder_ndk, libc, libcamera2ndk, libjnigraphics, libmediandk, libnativehelper, libnativewindow, libneuralnetworks, libvulkan, libwebviewchromium_plat_support) | 없음(번역기 안에 들었다) |
| `lib64/arm64/` | arm64 라이브러리 56개(bionic, libc++, libEGL과 GLES, libvulkan, ICU, libandroid, libmediandk, RenderScript 등) | 같은 56개 |
| `bin/arm64/` | `app_process64`, `linker64` | 같음 |
| `bin/ndk_translation_program_runner_binfmt_misc_arm64` | 있음 | 있음 |
| `etc/binfmt_misc/arm64_exe`, `arm64_dyn` | 있음 | 있음 |
| `etc/ld.config.arm64.txt` | 있음 | 있음 |
| `etc/cpuinfo.arm64.txt` | 있음 | 없음 |
| `etc/berberis/cpuinfo.arm64.txt` | 없음 | 있음 |

- 두 binfmt_misc 규칙은 `/system/bin/ndk_translation_program_runner_binfmt_misc_arm64`를 실행한다. DSA의 init 스크립트가 묶음의 규칙을 등록하므로 이미지의 `etc/init/ndk_translation.rc`는 필요 없다. 그 스크립트는 `/system/etc`를 덮기 전에 읽히므로 넣어도 쓰이지 않는다.
- 32비트 파일(`etc/binfmt_misc/arm_exe`, `arm_dyn`, `ld.config.arm.txt`, `cpuinfo.arm.txt`)도 있지만 32비트 라이브러리(`lib/arm`)는 없다. DSA 게스트에 32비트 zygote가 없으므로 넣지 않는다.
- `libndk_translation.so`가 링크하는 x86_64 라이브러리(`liblog`, `libandroid`(36만), `libdl_android`, `libc++`, `libc`, `libm`, `libdl`)와 프록시가 링크하는 것(`libEGL`, `libGLESv2`, `libvulkan`, `libmediandk` 등)은 모두 AOSP 시스템 라이브러리다. arm64 라이브러리가 서로 링크하는 것도 `lib64/arm64/` 안에 있다.
- 꺼내는 파일은 API 36이 84개 30,536,301바이트, 37.0이 64개 32,242,207바이트다. 묶음 이미지는 압축하지 않은 erofs라 그보다 조금 크다(블록 단위로 놓인다).

### 결정

1. 호스트(명령줄)가 목록을 읽고 게스트와 같은 API 수준(Android 16은 36, 17은 37.0)의 안정판, 기본판(`base-extension`이 `false`가 아님), `google_apis` x86_64, `translatedAbis`에 `arm64-v8a`가 있는 이미지를 고른다. 여럿이면 부 버전이 가장 낮은 것(36보다 36.1을 뒤로), 그다음 리비전이 가장 높은 것이다. 목록의 `<url>`은 같은 폴더의 파일 이름이거나 `https://dl.google.com/` 주소일 때만 받는다.
2. 받은 zip은 크기와 SHA-1을 목록과 맞춘다. 다르면 거부하고 아무것도 바꾸지 않는다.
3. zip을 풀지 않고 `system.img`를 스트리밍으로 inflate하면서 GPT와 liblp를 읽고, `system` 구간만 임시 파일로 쓴다(디스크 전체를 쓰지 않는다). 그 ext4에서 위 표의 파일만 꺼낸다. 이 일은 Rust로 직접 한다(inflate, SHA-1, GPT, liblp, ext4 읽기, erofs 쓰기). 세 호스트 모두 같은 코드이고, `mkfs.erofs`나 다른 도구를 새로 쓰지 않는다. 다운로드는 각 호스트가 이미 쓰는 것(Windows는 WinHTTP, macOS와 Linux는 curl)으로 한다.
4. 꺼낸 파일은 FR-25 묶음 형식 그대로다(`arm-translation.json`의 이름 `Google ARM translator`, 브리지 `libndk_translation.so`, ABI `arm64-v8a`, 라이선스 `Android SDK License`). 그래서 설치, 검사, 부팅 값, 오버레이는 사용자 묶음과 같은 길을 지난다. 받은 이미지와 임시 파일은 성공해도 실패해도 지운다.

### 대가

- 한 번에 약 2 GB를 받고, 그동안 zip(약 2 GB)과 `system` 구간(약 1 GB)을 임시 폴더에 둔다.
- Google이 목록 형식이나 이미지 구조(예: `system`을 erofs로 바꾸기)를 바꾸면 읽지 못하고 거부한다. 그때는 이 절을 다시 조사한다.

### 확인하지 못한 것

- 이 번역기를 DSA 게스트(AOSP Cuttlefish 빌드)에 얹었을 때 `arm64-v8a` 전용 앱이 도는지. 에뮬레이터 빌드와 Cuttlefish 빌드의 시스템 라이브러리가 같은 AOSP 가지에서 나와도 빌드가 다르다. 실제 PC에서 확인한다(FR-25 수동 기준).
- 36.1 이미지가 36 게스트에 더 맞는지. 지금은 기본판(36)을 고른다.

## R15. Google Play 설치 도구: LiteGapps Core의 구조와, 다시 빌드하지 않고 얹을 때 권한이 서는 조건 (FR-32)

**기준.** 2026-11-07. SourceForge의 LiteGapps 폴더 네 곳(`litegapps/x86_64/36/core`, `x86_64/37/core`, `arm64/36/core`, `arm64/37/core`)의 RSS 목록을 받아 읽었다. `LiteGapps-core-x86_64-16.0-20261001-official.zip`(122,196,440바이트, MD5 `ea9945a6d63849fa9e51782edfe613a4`)과 `LiteGapps-core-arm64-17.0-20261001-official.zip`(MD5 `52d7a470ad47be3dce1504e03a149f8e`)을 `.scratch/`에 받아 `unzip`, `xz -lvv`, `tar -t`로 풀어 보았다. 받은 파일의 MD5는 목록 값과 같았다. AOSP `android16-release`의 `core/java/android/content/pm/PackagePartitions.java`, `core/java/android/os/Build.java`, `services/core/java/com/android/server/pm/Settings.java`, `services/core/java/com/android/server/pm/permission/PermissionManagerServiceImpl.java`, `services/core/java/com/android/server/SystemConfig.java`를 읽었다. 게스트에서 설치해 보지는 않았다.

### 배포처와 목록

- 빌드 하나는 `litegapps/<arch>/<api>/core/<yyyy-mm-dd>/LiteGapps-core-<arch>-<android>-<yyyymmdd>-official.zip`에 있다. `arch`는 `x86_64`, `arm64`(그 밖에 `arm`, `x86`)이고, API 36과 37이 모두 있다. x86_64에는 `core`와 `lite`만 있고, arm64에는 `basic`, `go`, `micro`, `nano`, `pixel`, `user` 등도 있다.
- `https://sourceforge.net/projects/litegapps/rss?path=/litegapps/<arch>/<api>/core`가 그 폴더의 파일을 최신 순으로 준다. 항목마다 경로(`<title>`), 크기(`filesize`), MD5(`<media:hash algo="md5">`)가 있다. 공개된 체크섬은 MD5뿐이다.
- 받는 주소는 `https://sourceforge.net/projects/litegapps/files/litegapps/<arch>/<api>/core/<날짜>/<파일>/download`이고, HTTPS 미러로 넘어간다. curl `-L`과 WinHTTP가 그대로 따라간다.
- 2026-11-07의 최신은 네 곳 모두 20261001이다. 크기는 x86_64/36 122 MB, x86_64/37 149 MB, arm64/36 215 MB, arm64/37 257 MB이다.

### zip의 구조

| 경로 | 내용 |
|---|---|
| `module.prop` | `litegapps_variant=core`, `litegapps_arch=x86_64`, `litegapps_sdk=36` |
| `files/files.tar.xz` | 앱과 설정 파일. arm64판에는 같은 파일이 최상위 `files.tar.xz`로도 있다. zip 안에서는 deflate로 싸였지만 줄지 않는다(stored 블록) |
| `modules/core/<이름>/<이름>-LiteGapps-Addon-<arch>-<android>.zip` | 덧붙이는 묶음. `module.prop`(`android_arch`, `android_sdk`), `system/` 아래 파일, 지울 앱 목록(`list-rm`) |
| `META-INF/`, `customize.sh`, `bin/<arch>/{xz,tar,toybox}`, `*.sh` | 폰의 리커버리나 Magisk가 설치할 때 쓰는 것 |

- `files.tar.xz`는 xz(LZMA2 필터만, 사전 64 MiB, 블록 2개, 블록마다 크기 기록, CRC64)이고, 풀면 267 MiB(x86_64/36)이다. tar 안에는 `<arch>/<api>/system/` 아래 `product/`와 `system_ext/`만 있다. 링크와 장치 파일은 없다.
  - `product/priv-app/GmsCore`(183 MB), `product/priv-app/Phonesky`(90 MB)
  - `product/app/GoogleCalendarSyncAdapter`, `GoogleContactsSyncAdapter`
  - `product/framework/com.google.android.dialer.support.jar`
  - `product/etc/permissions/`(`privapp-permissions-google*.xml`, `com.google.android.gms.xml`, `com.android.vending.xml` 등), `etc/default-permissions/`, `etc/sysconfig/`(`google*.xml`, `pixel_experience_*.xml`, `preinstalled-packages-*.xml`), `etc/preferred-apps/`
  - `system_ext/priv-app/GoogleServicesFramework`, `system_ext/etc/permissions/privapp-permissions-google-se.xml`, `com.google.android.gsf.xml`
- x86_64/36의 덧붙이는 묶음은 Common(권한과 sysconfig 파일의 새 판), GoogleExtShared, GoogleFeedback, GooglePartnerSetup, GoogleRestore, SetupWizard, PixelSetupWizard이다. arm64/37에는 GoogleFeedback이 없다.
- `customize.sh`는 tar의 `<arch>/<api>/system/*`을 시스템으로 복사하고(API 29 이상이면 `product` 아래로), 덧붙이는 묶음을 차례로 깐다. 묶음마다 `android_sdk`와 `android_arch`가 기기와 다르면 거부한다.

### 다시 빌드하지 않고 얹을 때 권한이 서는 조건 (AOSP android16-release)

1. **특권 권한 허용 목록은 앱과 같은 파티션의 것만 본다.** SystemConfig는 `privapp-permissions` 항목을 그 파일의 경로가 `Environment.getProductDirectory()`(`/product/`), `getSystemExtDirectory()`(`/system_ext/`), `getVendorDirectory()`로 시작하는지로 나누어 따로 모은다. `PermissionManagerServiceImpl.checkPrivilegedPermissionAllowlist`는 앱이 있는 파티션의 목록만 본다. `ro.control_privapp_permissions=enforce`이면 목록에 없는 특권 권한은 부팅 때 위반으로 모인다. 그래서 `/product/priv-app`의 GmsCore와 `/product/etc/permissions`의 목록, `/system_ext/priv-app`의 GoogleServicesFramework와 `/system_ext/etc/permissions`의 목록이 각각 같은 경로로 보여야 한다. SystemConfig는 `/product/etc/sysconfig`, `/product/etc/permissions`, `/system_ext/etc/...`를 디렉터리째 읽고, PackagePartitions는 `/product/priv-app`과 `/system_ext/priv-app`을 특권 앱 폴더로 본다. 오버레이를 파티션 자리(`/product`, `/system_ext`)에 그대로 얹으면 어느 경로도 바뀌지 않는다.
2. **기본 권한(`etc/default-permissions`)은 첫 부팅이나 업그레이드 때만 준다.** `Settings.RuntimePermissionPersistence.isPermissionUpgradeNeeded`는 사용자별로 저장해 둔 지문이 `PackagePartitions.FINGERPRINT + "?pc_version=" + 권한 컨트롤러 버전`과 다를 때만 참이고, 그때만 기본 권한 정책이 돈다. `PackagePartitions.FINGERPRINT`는 `ro.build.fingerprint`와 시스템 파티션(system, vendor, odm, oem, product, system_ext)마다의 `ro.<파티션>.build.fingerprint`를 `SystemProperties.digestOf`로 합친 값이다. 그래서 이미 쓰던 사용자 디스크에 Google 앱을 얹기만 하면 지문이 같아, GmsCore와 동기화 앱이 위치, 연락처, 캘린더 같은 기본 권한을 받지 못한다. 새로 나타난 시스템 앱을 사용자 종류별 허용 목록대로 사용자마다 설치하는 일도 업그레이드 경로에서 일어난다.
3. **oem 파티션의 지문은 앱이 보지 않는다.** `Build.getFingerprintedPartitions()`는 bootimage, odm, product, system_ext, system, vendor만 나열한다. `Build.isBuildConsistent()`는 system과 vendor만 비교한다. DSA 이미지에는 oem 파티션이 없으므로 `ro.oem.build.fingerprint`를 정하는 쪽은 DSA뿐이다.

### 결정

1. 받는 것은 Core 빌드다. 목록에서 이름이 `LiteGapps-core-<arch>-<android>-<yyyymmdd>-official.zip`이고 폴더가 날짜 모양인 것 가운데 날짜가 가장 늦은 것을 고른다. 받은 파일의 크기와 MD5가 목록과 같아야 쓴다. `arch`와 API는 실행 중인 게스트가 알리는 `ro.product.cpu.abi`(x86_64는 `x86_64`, arm64-v8a는 `arm64`)와 `ro.build.version.sdk`로 정한다.
2. 이미지에는 tar와 덧붙이는 묶음의 `product/`, `system_ext/` 아래 `app`, `priv-app`, `etc`, `framework`만 넣는다. 파티션 구조를 그대로 두므로 허용 목록이 앱과 같은 파티션에 남는다. 나머지(`vendor`, `lib64`, 설치 스크립트와 도구)는 넣지 않는다. zip, tar, 덧붙이는 묶음 어디에든 `..`나 절대 경로, 드라이브 이름이 있으면 빌드 전체를 거부한다. `module.prop`의 arch나 API가 게스트와 다르거나, 그 arch와 API 아래에 GmsCore와 Phonesky가 없거나, 덧붙이는 묶음의 arch나 API가 다르면 거부한다. 거부하면 저장된 상태는 그대로다.
3. 덧붙이는 묶음 가운데 SetupWizard, PixelSetupWizard, GoogleRestore는 넣지 않는다. 설정 마법사는 HOME 활동으로 DSA 에이전트의 HOME을 밀어내는데, DSA에서는 호스트가 셸이다(D6). GoogleRestore는 마법사가 부르는 복원 단계다. 계정 추가와 Play 로그인은 GmsCore의 자체 화면으로 된다. 나머지(Common, GoogleExtShared, GoogleFeedback, GooglePartnerSetup)는 넣는다.
4. 게스트는 bootconfig에 `androidboot.dsa.gapps=on`이 있을 때만(`dsa-gapps.rc`, `on post-fs-data && property:ro.boot.dsa.gapps=on`) 이미지를 loop 장치로 올린다. 레이블은 `context=u:object_r:system_file:s0`으로, 원래 `/product`와 `/system_ext`의 앱과 설정 파일과 같다. 그 위에 overlayfs로 `lowerdir=/mnt/dsa-gapps/product:/product`를 `/product`에, `system_ext`도 같은 방식으로 얹는다. zygote와 system_server가 시작하기 전이다.
5. 같은 조건에서 product `build.prop`이 `/system/etc/dsa/gapps-on.prop`을 가져와 `ro.oem.build.fingerprint`를 정한다(조건이 없으면 아무것도 정하지 않는 `gapps-off.prop`). 그러면 `PackagePartitions.FINGERPRINT`가 바뀌어 그 부팅이 업그레이드가 된다. 패키지 관리자는 시스템 앱을 다시 훑고, 새 앱을 사용자마다 설치하고, 기본 권한을 준다. 앱이 읽는 지문은 바뀌지 않는다. 제거하면 값이 사라져 다시 업그레이드가 되고, 사라진 앱이 정리된다. 가져오는 줄은 ARM 번역의 가져오는 줄 바로 앞에 둔다(ARM 쪽이 끝줄이어야 한다).
6. ABI 순서: `arm-translation-on.prop`의 목록은 `x86_64,arm64-v8a`이다. 패키지 관리자와 Play는 목록의 앞쪽 ABI를 고르므로, 번역기를 켜도 Play 서비스와 시스템 앱의 갱신은 x86_64판으로 온다. 이미지 검사가 x86_64이 맨 앞인지 확인한다.
7. erofs 이미지는 호스트가 직접 쓴다(`dsa/host/core/src/erofs.rs`). 압축하지 않는 평면 배치, 32바이트 inode, 디렉터리와 일반 파일만 쓰고, 파일 데이터는 도착하는 대로 쓰고 inode와 디렉터리는 마지막에 데이터 뒤에 쓴다. zip은 APK를 읽던 코드(`apk_info::zip`, `inflate`)로, `files.tar.xz`는 새로 쓴 xz/LZMA2 해독기(`gapps/xz.rs`, xz-embedded의 해독 방식)와 흘려 읽는 tar 해석기로 읽는다. MD5도 직접 계산한다. Windows, Linux, macOS가 같은 코드를 쓰고, mkfs.erofs나 xz, Python 같은 도구가 필요 없다. 받기는 이미지 업데이트가 쓰는 `Fetch`(Windows는 WinHTTP, Linux와 macOS는 curl)를 그대로 쓴다. Google의 ARM 번역기로 묶음을 만들 때(R14) 쓰는 `Builder`는 트리 전체를 메모리에 두므로, 수백 MiB인 Google 앱에는 파일을 받는 대로 쓰는 `Stream`을 같은 모듈에 두고 폴더 배치와 inode, 슈퍼블록 부호화를 함께 쓴다.
8. 인증되지 않은 기기: DSA의 안드로이드는 Google이 인증한 기기가 아니므로 Google 로그인이 막힐 수 있다. 사용자는 `https://www.google.com/android/uncertified/`에 Google Services Framework Android ID를 등록한다. 에이전트가 GSF의 `content://com.google.android.gsf.gservices`에서 `android_id`(10진수)를 읽어 호스트에 알리고, `dsa gapps status`와 설정 앱이 보여 준다.

### 검증

- 해독기의 논리는 같은 코드를 줄 단위로 옮긴 Python 시험판(`.scratch/`)으로, `xz` 5.x가 만든 시험 파일 여섯 개(기본, 블록 4 KiB, `-9e`와 SHA-256 검사, `lc=1,lp=2,pb=1`, `preset=0`과 검사 없음, 청크 둘 이상)를 풀어 원본과 같음을 확인했다. 같은 파일들이 `gapps/testdata/`에서 Rust 테스트로 돈다.
- erofs 이미지는 테스트 안의 읽기 코드로 되읽고, Linux CI에서는 erofs-utils의 `fsck.erofs --extract`로 풀어 내용을 비교한다(`fr32_erofs_utils_read_the_image_back_when_they_are_installed`).

### 대가

- 설치하거나 제거한 뒤의 첫 부팅은 업그레이드라 오래 걸린다(모든 패키지를 다시 훑고 컴파일 상태를 맞춘다).
- 서비스는 만드는 동안 압축된 `files.tar.xz`(약 100 MB)와 해독 사전(64 MiB)을 메모리에 둔다. 받은 zip과 만든 이미지는 서비스 폴더에 잠시 있고, 끝나면 지운다. 이미지(270 MB 안팎)는 사용자 디스크에 한 벌 남는다.
- MD5만 공개되므로, 무결성은 받은 파일이 목록과 같다는 데까지다. 목록과 파일이 같은 곳(SourceForge)에서 오므로 배포처 자체가 바뀐 것은 막지 못한다.

### 확인하지 못한 것 (수동 확인)

- 실제 게스트에서 overlay 위의 GmsCore, Phonesky, GoogleServicesFramework가 특권 권한과 기본 권한을 받는지(`dumpsys package com.google.android.gms`의 granted 목록), Play 로그인과 캘린더, 주소록 동기화가 되는지.
- overlayfs가 init의 자격으로 아래 파일을 읽을 때 SELinux 거부가 없는지(`dmesg | grep avc`).
- 에이전트가 `READ_GSERVICES` 권한 없이 gservices에서 `android_id`를 읽을 수 있는지. 못 읽으면 ID는 비어 있고 설정 앱은 안내만 보인다.
- ARM 번역기를 켠 채 Play가 Play 서비스를 x86_64판으로 갱신하는지.

## R16. 표준 GitHub 러너에서 Digitalis 빌드하기 (FR-25, FR-27)

R9는 Digitalis를 기본 번역기로 넣지 못한 이유로 빌드 비용을 들었다. 트리 전체가 `out/`까지 약 300 GB이기 때문이다. 이 절은 GitHub의 표준 러너(ubuntu-24.04, 4 vCPU, 16 GB RAM, 작업당 6시간, 기본 여유 디스크 약 14 GB)만으로 Android 16과 17의 번역기를 빌드하는 방법을 조사한 기록이다. 2026-11-07에 확인했다.

### 확인한 자료

- Digitalis 사이트의 글 "Digitalis on AOSP 17, and the end of android-latest-release"(2026-10-30)와 "Eight projects building on Digitalis"(2026-10-27). `android16`, `android17` 가지가 있고 `android-latest-release`는 더 이상 쓰지 말라고 한다.
- `DigitalisX64/manifest`의 `default.xml`과 `digitalis.xml`(`android16` c04ff67, `android17` 9cd1750). AOSP 쪽은 `android16-qpr2-release`, `android17-release`를 따른다. Digitalis는 `frameworks/libs/binary_translation`, `device/generic/goldfish`를 자기 저장소로 바꾸고 `digitalis`, `sample/hellodigitalis`를 더한다. GitHub 원격을 `git@github.com:`(ssh)으로 적는다.
- `platform_frameworks_libs_binary_translation`(`android17` abefbe2, `android16` 8ab8e93)의 `Android.bp`, `berberis_config.mk`, `enable_arm64_to_x86_64.mk`, `prebuilt/`. AOSP `native_bridge_support`(`android17-release`)의 `native_bridge_support.mk`와 `android_api/`.
- Digitalis 저장소의 `scripts/build-and-package-prebuilts.sh`, `docker/build-digitalis.sh`, goldfish의 `sdk_phone64_x86_64_digitalis.mk`와 `board/emu64xa/BoardConfig.mk`.
- `icy-person/berberis-android17`의 `.github/workflows/google-berberis-arm64.yml`과 최근 40회 실행 기록.
- `denialwm/droidloom`의 `docs/BUILDING.md`, `android/manifest/README.md`, `m2-sparse-source-lock.json`, `native-bridge-lock.json`, `android/native-bridge/product.mk`.
- AOSP `build/soong`의 `ui/build/config.go`, `ui/build/ninja.go`, `cc/config/global.go`, `build/release`의 플래그 값, `build/make/target/product/module_common.mk`(두 가지 모두).

### berberis-android17의 동기화가 실패하는 이유

최근 40회 실행(2026-09-29부터 2026-11-07까지 매일)이 모두 "Sync Android PDK" 단계에서 끝났다. 단계는 결론 없이 40분에서 95분 뒤에 멈추고, 작업의 주석은 거의 매번 러너 자신의 로그를 쓰지 못한 `System.IO.IOException: No space left on device`다. 한 번은 "The hosted runner lost communication with the server"였는데, 이것도 디스크가 찬 러너에서 흔한 증상이다. 원인은 디스크다.

- `repo sync -g pdk`의 `pdk` 그룹은 생각보다 크다. `android17` 매니페스트의 1,087개 프로젝트 중 852개(`android16`은 1,013개 중 811개)가 `pdk`에 든다. darwin용 Clang, 두 가지 Rust 툴체인, NDK, SDK, VNDK 스냅숏, `frameworks/base`까지 들어 있어 사실상 트리 전체다.
- `--partial-clone --clone-filter=blob:limit=5M`은 받을 때만 큰 파일을 미룬다. `repo`가 작업 트리를 모두 체크아웃하므로 미룬 파일도 결국 받아 쓴다. 디스크를 줄이지 못한다.
- 러너의 미리 깔린 SDK와 툴체인을 지우지 않아 루트 디스크의 여유가 약 14 GB에서 시작한다.
- 네트워크나 빠진 프로젝트 문제는 아니었다. 실패한 실행 어느 것도 받기 오류를 남기지 않았다.

이 워크플로는 동기화를 넘었더라도 쓸 수 있는 번역기를 만들지 못한다. `sdk_phone64_x86_64_riscv64`로 lunch하므로 네이티브 브리지 게스트가 riscv64이고, arm64 게스트 라이브러리(`.native_bridge` 변형)는 만들어지지 않는다. 또 지금 쓰지 말라고 한 `android-latest-release`를 따른다.

### droidloom의 방법

droidloom은 Digitalis에서 갈라진 번역기 Teto를 큰 자체 러너(32 GB RAM, 논리 CPU 16개, 여유 120 GiB)에서 빌드한다. 고르는 방법은 이렇다.

- `repo sync`를 쓰지 않는다. 고정한 AOSP 슈퍼프로젝트의 gitlink에서 프로젝트마다 정확한 커밋을 잡아 잠금 파일(`m2-sparse-source-lock.json`, 프로젝트 225개)에 적고, 그 목록만 받는다.
- 큰 프로젝트는 git의 cone 모드 부분 체크아웃(`sparse_paths`)으로 필요한 폴더만 받는다(`frameworks/base`, `hardware/interfaces`, `prebuilts/sdk`, `prebuilts/tools` 등).
- 프레임워크와 시스템 파티션은 빌드하지 않고 공개 CI 이미지(`aosp_cf_x86_64_only_phone`)의 `system`, `system_ext`, `product`를 쓴다.
- 번역기 제품 설정은 `berberis_config.mk`를 포함하고 `soong_config_set,berberis,translation_arch,arm64_to_x86_64`를 정한다.

DSA가 가져온 생각은 슈퍼프로젝트로 커밋을 고정한 잠금 파일, 부분 체크아웃, 공개 이미지의 재사용이다. 코드는 가져오지 않았고, 스크립트는 이 저장소에서 따로 썼다.

### AXRB와 Refract Native의 경로

두 프로젝트는 번역기의 핵심(디코더, 해석기, 가벼운 JIT, 최적화 JIT, 어셈블러, 번역 캐시)을 CMake와 clang-cl로 AOSP 밖에서 빌드한다. 리눅스 계층(시그널, 스레드, 시스템 호출, 실행 메모리)은 자기 코드로 바꾸고, 네이티브 브리지와 bionic을 쓰지 않는다. AXRB 스스로 "This is a native Windows adapter, not Android NativeBridge"라고 한다.

DSA에 필요한 것은 안드로이드의 네이티브 브리지다. 곧 `libberberis_arm64.so`(NativeBridge 인터페이스), 프록시 라이브러리 22개, 프로그램 실행기, 그리고 bionic을 고친 arm64 게스트 라이브러리(`libc`, `libm`, 링커, `app_process`, 스텁 라이브러리)다. 이것들은 Soong 모듈(`native_bridge_supported`, `.native_bridge` 변형, `soong_config` 변수)과 bionic 소스에 묶여 있다. CMake로 다시 쓰면 Digitalis의 빌드를 따로 하나 유지하는 셈이고, Digitalis가 바뀔 때마다 깨진다. 이 경로는 쓰지 않는다.

### 게스트 쪽 파일과 그 출처

번역기가 기대하는 파일은 `berberis_config.mk`의 `BERBERIS_DISTRIBUTION_ARTIFACTS_ARM64`(74개)다. Refract가 쓰는 Digitalis 배포판의 "74 artifacts"가 이것이다. `ld.config.arm64.txt`는 게스트 라이브러리를 `/system/lib64/arm64`와 `/system/lib64/arm64/bootstrap`에서 찾는다. `native_bridge_support.mk`는 게스트 라이브러리를 둘로 나눈다.

- 고친 게스트 라이브러리(`NATIVE_BRIDGE_MODIFIED_GUEST_LIBS`): `libc`, `libm`, `libEGL`, `libGLESv1_CM`, `libGLESv2`, `libGLESv3`, `libvulkan`, `libandroid`, `libandroid_runtime`, `libbinder_ndk`, `libcamera2ndk`, `libmediandk`, `libnativewindow`, `libnativehelper`, `libjnigraphics`, `libneuralnetworks`, `libaaudio`, `libamidi`, `libOpenSLES`, `libOpenMAXAL`, `libwebviewchromium_plat_support`. 호출을 호스트의 x86_64 라이브러리로 넘기는 스텁이다. 링커(`native_bridge_guest_linker`), `app_process`, `libnative_bridge_vdso`, Digitalis의 `libgui` 스텁도 같다. arm64 이미지의 같은 이름 라이브러리는 진짜 구현이라 브리지를 거치지 않으므로 쓸 수 없다. 이것들은 빌드한다.
- 원래 게스트 라이브러리(`NATIVE_BRIDGE_ORIG_GUEST_LIBS`): `libandroidicu`, `libicu`(와 `libicuuc`, `libicui18n`), `libcrypto`, `libssl`, `libsqlite`, `libcompiler_rt`, `libcutils`, `libutils`, `liblog`, `libz`, `libsync`, `libstdc++`, `libdl`, `libdl_android`, 그리고 의존 라이브러리 `libc++`, `libbase`, `libvndksupport`, `ld-android`. 같은 소스를 arm64로 빌드한 것이라 공개 arm64 빌드의 것과 같은 코드다.
  - ICU 넷(`com.android.i18n` APEX), `libcrypto`와 `libssl`(`com.android.conscrypt` APEX), `libsqlite`(`SYSTEM/lib64`)는 DSA가 고정한 arm64 이미지(FR-27, `inputs.json`)에서 가져온다. 고친 라이브러리 어느 것도 이것들에 링크하지 않으므로 빌드 그래프에서 빠지고, `external/icu`, `external/boringssl`, `external/sqlite`를 받지도 빌드하지도 않는다.
  - 나머지(`libcutils`, `liblog`, `libbase`, `libz`, `libc++`, `libdl`, 링커와 짝인 `ld-android` 등)는 고친 `libc`와 링커가 어차피 빌드해 링크하므로 함께 빌드한다. bionic 내부 인터페이스와 짝이 맞아야 하는 것들이라 이미지의 것을 섞지 않는다.
  - arm64 이미지는 `aosp_cf_arm64_only_phone`(armv8-a)이고, Digitalis 보드도 `TARGET_NATIVE_BRIDGE_ARCH_VARIANT := armv8-a`다.
- 프록시 라이브러리(x86_64)는 진짜 프레임워크 라이브러리(`libandroid_runtime`, `libmediandk`, `libEGL` 등 18개)에 링크한다. 이것들을 빌드하면 `libhwui`, Skia, 미디어 스택까지 프레임워크 대부분을 빌드하게 된다. 그래서 고정한 x86_64 이미지에서 꺼내 `cc_prebuilt_library_shared`(`prefer: true`)로 링크한다. 프록시는 바로 그 이미지 위에서 돌므로 정확히 같은 라이브러리에 링크하는 셈이다. 헤더는 해당 프로젝트에서 `include` 폴더만 받아 하나의 헤더 모듈로 내보낸다.

### 빌드 설계

- 잠금 파일 `dsa/guest/arm-translation/digitalis-lock.json`: 버전마다 Digitalis 매니페스트 커밋, AOSP 슈퍼프로젝트 커밋, 받을 프로젝트(Android 17은 53개, 16은 51개)와 각 커밋. AOSP 프로젝트의 커밋은 슈퍼프로젝트의 gitlink에서, Digitalis 프로젝트의 커밋은 가지 끝에서 `update-lock.py`가 잡는다. 받기는 GitHub 원격을 https로 바꾼다. 러너에는 ssh 키가 없다.
- 받기(`.github/scripts/translator/fetch-source.py`): `repo` 대신 프로젝트마다 고정 커밋 하나를 `--depth=1`로 받는다. 부분 체크아웃 프로젝트는 `--filter=blob:none`과 sparse checkout으로 필요한 파일의 블롭만 받는다. Clang은 `build/release`의 `RELEASE_BUILD_CLANG_VERSION`(16: `clang-r563880c`, 17: `clang-r584948b`)이 고른 한 판만 받는다. 매니페스트의 linkfile을 만들고 각 `.git`은 지운다.
- 제품: goldfish 전화 제품 대신 AOSP가 모듈만 빌드할 때 쓰는 `module_common.mk`(Soong만 쓰는 빌드)와 `core_64_bit_only.mk`에서 시작한 `dsa_translator` 제품을 넣는다. 보드는 x86_64 단독에 `TARGET_NATIVE_BRIDGE_ARCH := arm64`(emu64xa와 같다)다. 제품 설정이 기기와 앱 makefile을 읽지 않는다.
- 빌드(`build.sh`): `ALLOW_MISSING_DEPENDENCIES=true`, `SOONG_ONLY=true`, `SOONG_NINJA=ninja`(17은 기본이 siso다), `SKIP_ABI_CHECKS=true`, ccache(`CC_WRAPPER`, `ALLOW_NINJA_ENV`). 모듈 이름 대신 묶음에 들어갈 설치 경로 67개와 `berberis_arm64_host_tests`만 빌드 대상으로 준다. `-k`로 한 번에 오류를 모두 모으고, 실패하면 찾지 못한 모듈과 경로를 요약한다.
- 시험: 호스트 테스트를 돌리고 XML 보고서를 남긴다.
- 묶음: `assemble-digitalis.py collect`가 빌드 산출물과 arm64 이미지의 라이브러리를 아키텍처를 확인하며 모으고, `make-package.py`가 erofs `system.img`와 `arm-translation.json`(이름 Digitalis, 버전 `<major>-<번역기 커밋 12자>`, Apache-2.0, `arm64-v8a`)을 만든다. Digitalis의 `LICENSE`와 받은 커밋 목록을 `system/etc/digitalis/`에 넣는다.
- 캐시: ccache만 버전마다 3 GB까지 GitHub 캐시에 둔다. 실패하거나 시간이 다 된 실행도 저장하므로 다음 실행이 이어 간다. 소스는 캐시하지 않는다. 버전마다 수 GB라 저장소 전체 한도(약 10 GB)를 넘고, googlesource에서 다시 받는 시간이 캐시를 내려받는 시간과 비슷하다.
- 배포: 이미지 배포 워크플로가 develop에서 성공한 가장 최근 "Translator build" 실행 중 지금 잠금의 버전을 가진 것을 찾아, x86_64 이미지마다 `arm-translation.zip`을 배포물에 함께 올리고 `image.json`의 `arm_translation`에 적는다. arm64 이미지는 받지 않고, `make-image.py`와 `check-image.py`가 그것을 막는다.

### 단계별 예상 (실측 전, 버전 하나, 러너 하나)

| 단계 | 디스크 | 시간 |
|---|---|---|
| 러너 정리(SDK, 툴체인, Docker 이미지 삭제) | 루트 여유 약 14 GB에서 약 45 GB 이상으로, `/mnt`가 더 크면 그쪽에 트리 | 2 ~ 4분 |
| 고정 이미지 둘 받기와 라이브러리 꺼내기 | 잠시 약 6 GB(target_files, otatools, dexpreopt 두 벌), 끝나면 수십 MB | 3 ~ 6분 |
| 소스 받기(프로젝트 51 ~ 53개) | 약 10 ~ 13 GB(Clang 한 판 약 3 GB, Rust 툴체인 한 판 약 1.5 ~ 2 GB, build-tools 약 1.5 GB, Go 약 0.5 GB, 나머지) | 10 ~ 25분 |
| Soong 부트스트랩과 분석 | `out/` 1 ~ 2 GB, RAM 4 ~ 8 GB | 10 ~ 20분 |
| 컴파일(번역기를 기기용과 호스트용으로 두 번, arm64와 x86_64 bionic, libc++ 등) | `out/` 15 ~ 25 GB, ccache 최대 3 GB | 처음 2 ~ 3.5시간, ccache가 차면 30 ~ 60분 |
| 호스트 테스트(약 3,700개) | 작다 | 5 ~ 20분 |
| 묶음 만들기와 올리기 | 묶음 약 50 ~ 100 MB | 2분 |

최대 사용량은 소스와 `out/`과 ccache를 합해 약 30 ~ 40 GB다. 첫 실행이 6시간을 넘어도 ccache가 남으므로 다시 실행하면 이어 간다. 그래도 안 되면 단계를 나눈다(분석과 컴파일을 다른 작업으로).

### 결정

- Digitalis를 Soong 안에서, 잠금 파일로 고른 줄인 트리로, 표준 러너에서 빌드한다. CMake 재작성은 하지 않는다.
- 고친 게스트 라이브러리와 번역기는 빌드하고, ICU, BoringSSL, SQLite는 arm64 이미지에서, 프록시가 링크하는 프레임워크 라이브러리는 x86_64 이미지에서 가져온다.
- 묶음은 x86_64 이미지의 배포물에 기본 번역기로 함께 싣고, arm64 이미지에는 싣지 않는다.

### 첫 실행(run 42385312685, android17)과 고친 것

러너 정리, 이미지 라이브러리 꺼내기, 소스 받기는 통과했다. 빌드 단계는 7초 만에 끝났다. `soong_ui`를 만드는 microfactory가 `github.com/akrylysov/pogreb`를 `external/pogreb`에서 찾는데 그 프로젝트가 없었다(`build/soong/scripts/microfactory.bash`의 `-pkg-path`). 빌드가 그 앞에서 멈추었으므로 Soong 분석의 오류는 하나도 드러나지 않았다.

그래서 한 번에 모두 찾도록 빌드 없이 트리를 흉내 냈다. 잠금의 프로젝트마다 빌드 파일(`*.bp`, `*.go`, `go.mod`, `*.mk`, `*.bash`)만 같은 부분 체크아웃 규칙으로 받아(버전마다 약 230 MB), 다음 셋을 확인했다.

1. `soong_ui`의 Go 패키지(microfactory의 `-pkg-path` 대응)와 `soong_build`에 들어가는 `bootstrap_go_package`(플러그인 포함)의 의존이 모두 트리에 있는가.
2. `.bp` 파일이 쓰는 모듈 형식이 모두 트리의 Go 코드에 등록되어 있고, `soong_config_module_type_import`의 `from` 파일과 `build = [...]`가 모두 있는가.
3. 묶음의 대상 모듈에서 시작해 의존(`*_libs`, `defaults`, `rustlibs`, `required`, `srcs`의 `:모듈`, `//경로:모듈` 등)을 따라갔을 때 정의가 없는 모듈은 무엇인가.

찾은 것과 더한 것:

- `external/pogreb`: `soong_ui`와 blueprint(`pogreb`, `pogreb-fs`). 16과 17 모두.
- Rust: 17의 bionic `libc`는 `libicu4x_bionic`(Rust, ICU4X 상자 29개), `libbionic_panic_abort`, `liblibc_alloc_rust`(`system/librustutils/no_std`)를 정적으로 넣고, 게스트 링커(`linker_bin_template`)도 뒤의 둘을 넣는다. 16도 `libicu4x_bionic`을 쓴다. 그래서 Soong이 정한 Rust 툴체인 한 판(17은 `prebuilts/rust-toolchain/linux-x86/1.93.1`, 16은 `prebuilts/rust/linux-x86/1.88.0`과 그 Soong 플러그인)과 `external/rust/android-crates-io`의 상자 29개만 받는다. 잠금의 `{rust}`는 `build/soong/rust/config/global.go`의 `RustDefaultVersion`으로 바뀐다.
- `external/google-highway`(17): x86_64 `libc`의 SIMD 문자열 함수가 `hwy_headers_only`를 쓴다.
- `system/timezone/output_data`: 게스트 `libc`와 x86_64 `libc`가 `required`로 `tzdata_prebuilt`, `tz_version_prebuilt`를 찾는다. 빠지면 그 모듈의 빌드가 실패한다.
- `system/media/audio`: `libhardware_headers`가 `libaudio_system_headers`를 내보낸다. 이것이 없으면 Vulkan 프록시와 번역기 본체가 쓰는 헤더 모듈이 깨진다.
- `packages/modules/common/sdk`와 `system/apex`의 루트 `Android.bp`: `libutils`의 기본값 `apex-lowest-min-sdk-version`이 거기 있고, 그 모듈 형식은 `system/apex/Android.bp`에서 가져온다.

남은 미정의 모듈은 모두 이 빌드가 만들지 않는 변형이다. 진짜 bionic 링커와 debuggerd(`linux_bionic` 호스트용), musl 호스트, Windows 호스트(`-lws2_32`), NDK 변형의 crt 개체, 호스트 `libnativehelper`의 `libdexfile_all_headers`다. `ALLOW_MISSING_DEPENDENCIES`로는 빌드하는 것만 실패하므로 두었다. 이 확인은 정적이라 Soong이 실제로 고르는 변형과 다를 수 있다. 다음 실행의 `m -k` 요약이 나머지를 보인다.

### 두 번째 실행(run 42389737141, android17)과 고친 것

soong_ui는 만들어졌고, 제품 설정(kati)에서 멈추었다. `build/make/core/soong_config.mk`가 `toolchain/pgo-profiles/sampling/afdo_profiles.mk`를 대시 없는 `include`로 읽는데, 그 프로젝트가 없었다(`Error getting 'pre product config' release config`). AFDO 목록은 `libc` 같은 모듈의 프로파일(`fdo_profile`)을 가리키므로 `sampling` 폴더째 받는다. 저장소 이름은 `platform/`이 붙지 않은 `toolchain/pgo-profiles`다.

이번에는 kati가 읽는 makefile도 흉내 냈다. `config.mk`, `envsetup.mk`, `product_config.mk`, `board_config.mk`, `soong_config.mk`, `release_config.mk`와 제품의 `inherit-product` 사슬에서 대시 없는 `include`와 `inherit-product`를 따라가, 트리에 없는 파일을 찾았다(16과 17 모두 40개를 읽었다). 없는 파일은 위의 하나뿐이었다. 변수로 이름을 짓는 include(`$(board_config_mk)`, `$(INTERNAL_BUILD_ID_MAKEFILE)` 등)는 모두 트리 안의 파일이다. 제품 설정에서 경로 때문에 멈추는 `$(error ...)`는 VNDK 판 검사뿐인데, 이 제품은 그 값을 정하지 않는다.

Soong 분석 단계는 흉내 낼 수 없는 부분이 남는다. 이 트리의 Java, APEX, 파일 시스템 모듈(`android_app` 15개, `runtime_apex`, `soong_filesystem_creator` 등)은 빌드하지 않지만 분석은 된다. 그 단계에서 의존 누락이 아닌 오류(싱글톤의 검사 등)가 나면 다음 로그에 나온다. 앞의 두 실행에서 로그 artifact가 비었던 것은 `.dsa-targets`와 `.dsa-sources.json`이 점으로 시작해 `upload-artifact`가 건너뛰었기 때문이다. `include-hidden-files`를 켜고 `soong_ui.log`와 `soong.variables`를 더했다.

### 세 번째 실행(run 42392409794, android17)과 고친 것

제품 설정과 release config는 통과했다(`lunch`가 `TARGET_PRODUCT=dsa_translator`, `BUILD_ID=CP2A.260605.016`, `SOONG_ONLY=true`를 보였다). 그다음 soong_ui가 PATH를 꾸미는 단계(`ui/build/path.go`)에서 멈추었다. `build.sh`가 정한 `TEMPORARY_DISABLE_PATH_RESTRICTIONS`는 이제 쓰지 않는 값이라, 정해져 있으면 soong_ui가 곧바로 끝낸다. 그래서 Soong 부트스트랩과 분석은 시작하지 않았다. 이 오류는 `error.log`가 아니라 콘솔과 `soong.log`에만 남으므로, 실패하면 `soong.log`의 끝도 보인다.

그 값을 빼면 PATH 제한이 켜진다. 빌드가 쓰는 `python3`와 기본 명령은 `prebuilts/build-tools/path/linux-x86`에 있고(잠금이 `path` 폴더를 받는다), ccache는 `CC_WRAPPER`에 절대 경로로 주므로 제한에 걸리지 않는다. soong_ui가 환경 변수 때문에 멈추는 다른 경우(JDK 실험 값, `BUILD_USERNAME` 없음)도 `build.sh`에 없다.

### 네 번째 실행(run 42394768870, android17)과 고친 것

처음으로 Soong까지 갔다. soong_ui, blueprint, `soong_build`(플러그인 포함)가 약 58초 만에 빌드되었고, Android.bp 분석이 끝까지 돌아 모듈마다 빌드 동작을 만드는 단계(`GenerateBuildActions`)에서 멈추었다. Go 의존과 모듈 형식에서는 오류가 없었다.

멈춘 곳은 `dex_bootjars`의 패닉이다(`Failed to lookup dex2oatd dependency`, `build/soong/dexpreopt/config.go`). `module_common.mk`가 기본 ART 설정을 가져오고, 보드가 dexpreopt를 끄지 않아서(`WITH_DEXPREOPT ?= true`), Soong이 부트 이미지를 만들려고 dex2oat를 찾았다. 트리에 ART가 없으므로 의존이 없고, 패닉은 다른 오류를 모으기 전에 분석 전체를 끝낸다. 그래서 이번 로그에는 이 하나만 있다.

보드 설정에 `WITH_DEXPREOPT := false`를 넣었다. 그러면 `dex_preopt_config.mk`가 앱과 부트 이미지의 dexpreopt를 모두 끄고(`DisablePreopt`, `DisablePreoptBootImages`), `IsDex2oatNeeded`가 거짓이 되어 dex2oat를 찾는 곳이 모두 빈 값을 받는다. Soong 안에서 dex2oat를 찾는 다섯 곳(`dexpreopt.go`, `dexpreopt_bootjars.go`)이 모두 이 검사를 거친다. 같은 이유로 프레임워크가 없는 트리에서 숨은 API 목록을 만들지 않도록 `UNSAFE_DISABLE_HIDDENAPI_FLAGS=true`를 둔다.

### 다섯 번째 실행(run 42396287578, android17)과 고친 것

dexpreopt를 끈 뒤 `dex_bootjars`는 지나갔고, 분석이 다시 `GenerateBuildActions`에서 패닉으로 멈추었다. 이번에는 `soong_filesystem_creator`가 제품으로부터 만든 `dsa_translator_generated_device`(`android_device`)가 target_files의 메타데이터를 모으다 없는 모듈의 출력을 읽었다(`android_device.go`의 `copyMetadataToTargetZip`, nil 포인터). Soong-only 빌드는 제품마다 기기와 파티션 이미지 모듈을 스스로 만드는데(`build/soong/fsgen`), 이 트리에는 그 재료가 없다.

`fsgen`은 묶지 않은(unbundled) 빌드에서는 아무것도 만들지 않는다(`shouldEnableFilesystemCreator`). 그래서 `build.sh`가 `TARGET_BUILD_UNBUNDLED=true`를 둔다. AOSP가 메인라인 모듈을 부분 트리에서 따로 빌드할 때(`module_*` 제품, `ALLOW_MISSING_DEPENDENCIES`)와 같은 방식이라, 기기 단위의 싱글톤(기기, 파티션, 부트 이미지, dist)이 꺼진 상태로 쓰이고 시험되는 경로다. `unbundled_builder`는 `TARGET_BUILD_APPS`가 비어 있으면 아무것도 하지 않는다. cc와 Rust 빌드는 이 값에 따라 달라지지 않고(`cc`, `rust`, `genrule`에 `UnbundledBuild()`를 보는 곳이 없다), 설치는 그대로 `out/target/product/dsa_translator`로 간다. 함께 정해지는 `TARGET_BUILD_USE_PREBUILT_SDKS`는 Java SDK에만 쓰인다.

앞을 내다보고 이 트리의 위험한 모듈도 살폈다. 기기 단위 모듈은 `build/make/target/product/generic`과 `gsi`의 `android_system_image`, `bionic/apex`의 `runtime_apex`, `sdk`, `module_exports`, `build/soong`의 `product_config`, `build_prop` 정도이고, 모두 메인라인 모듈의 부분 트리 빌드에도 있는 것들이다. dexpreopt는 이미 꺼져 있다.

### 여섯 번째 실행(run 42397789226, android17)과 고친 것

패닉 없이 분석이 끝까지 돌았다(`[100% 256/256]`). 오류는 하나였다. `bionic/apex/Android.bp`의 `com.android.runtime`(런타임 APEX)이 `system/sepolicy/apex/com.android.runtime-file_contexts`를 찾지 못했다. 분석의 다른 단계에서는 오류가 없었다. 앞에서 걱정한 `build/make/target/product/generic`과 `gsi`의 `android_system_image`는 이 단계를 지나갔으므로 그대로 둔다.

런타임 APEX에서 나오는 것은 묶음에 하나도 없다. 대상 파일에서 의존을 따라가도 `bionic/apex`의 모듈(`com.android.runtime`, 그 키와 인증서, `runtime-module-sdk`, `runtime-module-host-exports`, `bionic-linker-config`)에 닿지 않는다. 다른 `.bp`가 이 파일에서 모듈 형식을 가져오지도 않는다(`bionic/libc`의 `visibility`에 `//bionic/apex`가 있지만, Soong은 보이는 범위에 적힌 패키지가 있는지 묻지 않는다). 트리에 있는 APEX는 이것 하나다. 그래서 `system/sepolicy`와 APEX 키를 더하는 대신 이 파일을 트리에서 뺀다. 잠금에 `exclude`(체크아웃 뒤 지우는 파일)를 더했고, bionic이 `apex/Android.bp`를 뺀다.

### 일곱 번째 실행(run 42399261076, android17)과 고친 것

분석이 통과하고 컴파일이 시작되었다. 실패한 동작 1,663개 중 1,652개는 컴파일러 앞의 ccache가 `/home/runner/.cache/ccache/lock`을 만들지 못한 것이다(`Read-only file system`). soong_ui는 ninja를 nsjail 안에서 돌리고, 그 안에서 쓸 수 있는 곳은 `/tmp`와 `out/`뿐이다(`ui/build/sandbox_linux.go`의 `-B`). 그래서 캐시를 `/tmp/dsa-ccache`로 옮겼다. 워크플로의 캐시 복원과 저장도 같은 폴더를 쓰고, `build.sh`는 캐시가 그 두 곳 밖에 있으면 시작하지 않는다. 새 "Framework build" 워크플로도 같은 스크립트 구조라 함께 고쳤다(그쪽 `build.sh`에 남아 있던 `TEMPORARY_DISABLE_PATH_RESTRICTIONS`도 뺐다).

나머지 11개는 Python 빌드 도구(`gen_asm`, `gensyscalls`, `gen_intrinsics` 등)의 `missing dependencies: libsqlite, aprotoc`다. Soong은 모든 `python_binary_host`에 실행기용 `libsqlite`와 protobuf 컴파일러 `aprotoc`를 의존으로 붙인다(`build/soong/python/python.go`). 쓰는 실행기는 `prebuilts/build-tools`의 프리빌트(`py3-launcher-autorun64`)인데, 이 파일의 `DT_NEEDED`는 glibc 라이브러리뿐이고 SQLite를 링크하지 않는다. 이 빌드의 Python 도구에는 `.proto` 소스가 없다. 진짜를 빌드하려면 `external/sqlite`가 호스트 ICU(`external/icu`)를, `external/protobuf`가 abseil을 끌고 온다. 그래서 제품 폴더에 대역을 둔다. 빈 호스트 공유 라이브러리 `libsqlite`와, 실행되면 이유를 말하고 실패하는 `aprotoc`(`sh_binary_host`)다.

ccache 때문에 컴파일이 모두 실패해서, 진짜 컴파일 오류는 이번 로그에 아직 하나도 없다.

### 여덟 번째 실행(run 42402218071, android17)과 고친 것

ccache가 동작했고 컴파일이 약 19분 돌았다. `-k`로 모인 실패는 15개다. 14개는 프록시 라이브러리와 `libberberis_native_activity_arm64`가 프레임워크의 헤더(`android/rect.h`, `media/NdkImageReader.h`, `vulkan/vk_layer_interface.h`, `SLES/OpenSLES.h`, `OMXAL/OpenMAXAL.h`, `aaudio/AAudio.h`, `amidi/AMidi.h`, `camera/NdkCaptureRequest.h`, `android/binder_ibinder.h`, `android/hardware_buffer.h`, `android/native_window.h`, `android_runtime/AndroidRuntime.h`)를 찾지 못한 것이다. 헤더 파일은 모두 트리에 있었다. 컴파일 명령의 `-I` 목록에 그 폴더들이 없고 대신 `device/dsa/dsa_translator/headers`가 있었다. 헤더 모듈의 `export_include_dirs`에 적은 `../../../../frameworks/...`가 모듈 폴더 자체로 바뀐 것이다. 모듈은 자기 폴더 밖을 내보낼 수 없다.

그래서 `build.sh`가 내보낼 include 폴더(`headers/include-dirs.txt`, 18개)를 트리에서 `device/dsa/dsa_translator/headers/` 아래 같은 경로로 복사하고, 헤더 모듈은 그 복사본을 내보낸다. 목록의 폴더가 트리에 없으면 빌드 전에 멈춘다.

나머지 하나는 소스에서 빌드한 x86_64 `libnativehelper`의 링크였다. 버전 스크립트 `stub.map`이 비어 있었다(`unexpected EOF`). 이 라이브러리는 ART APEX의 것이고 `stubs`(`versions: ["S"]`)를 가진다. 이 축소 트리에서 그 판의 스텁 목록을 만드는 데 무엇이 빠졌는지는 로그로 알 수 없었다. 프록시가 링크하는 것은 게스트의 x86_64 시스템이 실제로 싣는 라이브러리이므로, 다른 프레임워크 라이브러리처럼 고정한 x86_64 이미지의 `com.android.art`에서 꺼내 프리빌트로 쓴다. 헤더(`libnativehelper/include`, `include_platform`)는 위의 복사본으로 내보낸다.

컴파일 동작은 다른 라이브러리의 링크를 기다리지 않으므로, 이번 로그에 모든 컴파일 오류가 이미 나왔다. 실패한 모듈에 링크하는 모듈의 링크는 시도되지 않았으므로, 다음 실행에서 링크 오류가 처음 보일 수 있다.

### 남은 위험과 확인할 것

- 프로젝트 목록은 읽어서 만든 첫 추정이다. 빠진 모듈은 빌드 로그의 "missing dependencies"로 드러나고, 그 프로젝트를 잠금에 더한 뒤 `update-lock.py --missing`으로 고정한다. 특히 Soong 플러그인(`aidl_interface` 같은 모듈 형식), Python 실행기 프리빌트, Rust(`aconfig`)가 더 필요할 수 있다.
- 헤더만 받는 프로젝트를 가리키는 `export_include_dirs`(`../../../../frameworks/...`)를 Soong이 받아들이는지 확인해야 한다. 안 되면 헤더를 제품 폴더로 복사한다.
- Soong만 쓰는 빌드에서 설치 경로를 빌드 대상으로 줄 수 있는지 확인해야 한다. 안 되면 모듈 이름으로 바꾼다.
- FR-25는 기본 묶음이 있는 x86_64 이미지가 처음부터 그 묶음으로 번역하고, 사용자가 다른 묶음으로 바꾼 뒤에도 기본 묶음으로 되돌릴 수 있다고 정한다. 이 절을 쓸 때는 그 호스트와 게스트 쪽 동작이 없었다. 아래 "기본 묶음의 자리와 binfmt_misc"가 그 뒤의 구현이다. 그때는 배포물의 zip을 풀어 `dsa arm-translation install`로 넣어야 한다. 제안하는 방법: x86_64 이미지의 시스템 파티션에 기본 묶음의 `system.img`를 넣고(`/system/etc/dsa/arm-translation/default.img`), 호스트는 사용자 묶음이 없고 설정이 켜져 있으면 `androidboot.dsa.arm_translation=default`를 넣으며, 게스트는 그 값에서 기본 이미지를 얹는다. 사용자 묶음을 지우면 기본으로 돌아간다. 상태 보고(`restart_needed`, 설정 앱의 이름과 버전)도 기본 묶음을 알아야 한다.
- 기본 묶음이 DSA 게스트에서 ARM64 전용 앱을 실제로 돌리는지는 PC에서 확인한다(FR-25의 수동 확인).

### 기본 묶음의 자리와 binfmt_misc (2026-11-08)

위의 제안대로 구현했다. 고른 이유와 확인한 것을 적는다.

- 자리: 기본 묶음의 `system.img`는 x86_64 이미지의 시스템 파티션(`/system/etc/dsa/arm-translation/default.img`)에 들어간다. 호스트가 이미지와 함께 받아 사용자 데이터에 두는 방법도 있었지만 쓰지 않았다. 시스템 파티션에 두면 이미지 업데이트(FR-14)의 서명 확인, 해시 확인, 시험 부팅, 되돌리기를 그대로 탄다. 컴퓨터의 모든 사용자가 한 벌을 함께 쓰고, 사용자마다 디스크로 보낼 필요가 없으며, 이미지와 번역기의 버전이 어긋날 수 없다. 이미지는 묶음 크기(약 50 ~ 100 MB)만큼 커진다.
- 호스트가 아는 법: `image.json`의 `arm_translation`에 `system_image`(그 경로)와 `system_image_sha256`이 있다. 호스트는 x86_64 이미지에서 그 경로를 말하는 항목만 기본 묶음으로 친다. 그래서 PR #373의 배포물처럼 zip만 있고 시스템 파티션에는 없는 이미지는 기본 묶음이 없는 것으로 다룬다.
- 고르기: 사용자가 설치한 묶음(자기 것이나 Google 것)이 있으면 `androidboot.dsa.arm_translation=on`, 없고 기본 묶음이 있으면 `=default`, 설정이 꺼져 있으면 아무것도 넣지 않는다. 묶음을 지우면 기본으로 돌아가므로 "기본 번역기 사용"은 설치한 묶음을 지우는 일이다. 게스트의 사용자 묶음 자리는 하나뿐이라 기본으로 돌아가면서 다른 묶음을 남겨 둘 곳이 없다.
- 다시 시작 안내: 게스트는 번역기가 얹혔는지만 보고하므로, 두 번역기 사이를 바꾼 것(실행 중에 Google 것을 설치한 경우 등)을 알 수 없다. 호스트는 부팅마다 넣은 번역기를 사용자 설정 폴더(`<user>.arm-translation-boot.json`)에 적고, 상태를 낼 때 그것과 지금의 선택을 비교한다. 제어 프로토콜은 바꾸지 않았다.
- `ro.boot.dsa.arm_translation=default`인데 기본 묶음이 없는 이미지는 `arm-translation-default.prop`도 없다. 가져올 파일이 없으므로 `x86_64`만 알린다. 이미지 검사는 arm64 이미지가 기본 묶음이나 그 속성 파일을 가지면 실패한다.

binfmt_misc: PR #373은 `dsa-arm-translation.rc`가 binfmt_misc를 마운트하지 않는다고 지적했다. 고정한 x86_64 입력(`aosp_cf_x86_64_only_phone-target_files-15581820.zip`)에서 확인했다.

- `SYSTEM/etc/init/hw/init.rc`에 binfmt_misc를 말하는 줄이 없다. `ro.enable.native.bridge.exec`에 걸린 동작도 없다. 그러므로 아무도 `/proc/sys/fs/binfmt_misc`에 binfmt_misc를 마운트하지 않고, 규칙을 `register`에 쓰는 `copy`는 procfs의 빈 디렉터리에 쓰다 실패한다. 앱이 실행하는 ARM64 프로그램이 번역기로 돌지 않는다.
- 플랫폼 정책(`plat_sepolicy.cil`): 그 디렉터리는 `proc`(`genfscon proc "/"`)이고, init에게 `proc` 디렉터리의 `mounton`이 없다. `neverallow`는 init과 `dexopt_chroot_setup`을 빼 두었으므로 더할 수 있다. 파일 시스템 `mount`는 init의 `fs_type` 규칙이 이미 덮고, `binfmt_miscfs` 파일 쓰기는 벤더 정책에 있다.
- 고친 것: 두 `copy` 앞에 `mount binfmt_misc binfmt_misc /proc/sys/fs/binfmt_misc nodev noexec nosuid`를 넣고, `arm-translation.cil`에 `(allow init proc (dir (mounton)))`와 `(allow init binfmt_miscfs (filesystem (mount)))`를 더했다. 기본 묶음 쪽 동작도 같은 순서다.
- 남은 확인: 실제 부팅에서 `cat /proc/sys/fs/binfmt_misc/arm64_exe`가 `enabled`이고, 앱이 실행하는 ARM64 실행 파일이 도는지는 PC에서 본다.

## R17. 정한 ABI로 설치하기와 ABI를 바꿔 다시 설치할 때의 데이터 (FR-25)

질문: 호스트가 설치하는 APK를 `arm64-v8a`로 설치하게 하려면, 그리고 "ARM으로 실행" 스위치로 이미 설치된 앱을 다른 ABI로 다시 설치하려면 Android 16과 17에서 무엇을 쓰는가. 다시 설치할 때 앱의 데이터는 남는가.

### 확인한 자료

| 자료 | 버전 |
|---|---|
| AOSP `frameworks/base` `core/java/android/content/pm/PackageInstaller.java` | `android16-release`, `android17-release` |
| AOSP `frameworks/base` `services/core/java/com/android/server/pm/PackageManagerShellCommand.java` | `android16-release` |
| 이 저장소의 에이전트(`AndroidPackageInstaller.kt`, `AndroidPackageUninstaller.kt`)와 권한 목록 | `develop` `0d832ed2` |

### 방법

android.googlesource.com의 웹 보기로 소스를 읽었다. 기기에서는 아직 확인하지 않았다.

### 찾은 것

1. SDK에는 ABI를 정하는 공개 API가 없다. Android 16의 `PackageInstaller.SessionParams`는 숨은 공개 필드 `public String abiOverride;`를 가지고, `pm install --abi`도 셸 명령에서 `sessionParams.abiOverride`를 채워 같은 세션 경로로 설치한다. 설치 크기 계산(`InstallLocationUtils.calculateInstalledSize`)도 이 값을 쓴다.
2. `android17-release`의 같은 파일은 웹 보기가 길이 제한으로 잘려 필드 선언 줄을 확인하지 못했다. 앞부분의 `InstallInfo`가 `params.abiOverride`를 쓰는 것은 같다.
3. 에이전트는 플랫폼 키로 서명된 시스템 앱이라 숨은 API 제한을 받지 않는다. 그래서 리플렉션으로 `abiOverride`를 채운다. 필드가 없으면 설치를 거부한다. 조용히 Android가 고른 ABI로 설치하면 사용자가 고른 것과 다른 결과가 나오기 때문이다.
4. 같은 패키지, 같은 서명, 같거나 높은 버전 코드의 전체 설치 세션은 교체 설치다. 교체 설치는 업데이트와 같은 경로라 앱 데이터(`/data/data/<package>`)를 지우지 않는다. 그래서 스위치는 기기에 있는 그 앱의 APK(기본과 분할)를 새 세션에 그대로 써서 ABI만 바꿔 다시 설치한다. 데이터는 남는다.
5. 교체가 거절될 수 있는 경우는 남는다. 같은 공유 사용자 ID를 쓰는 패키지끼리 ABI를 맞춰야 하는 경우(`INSTALL_FAILED_SHARED_USER_INCOMPATIBLE`)와 기존 앱을 교체할 수 없다는 거절(`INSTALL_FAILED_UPDATE_INCOMPATIBLE`)이다. 이때는 제거한 뒤 설치해야 하고, 데이터가 지워진다.

### 결정

- 호스트가 설치하는 APK는 `InstallApk.abi`로 ABI를 정하고, 에이전트가 그것을 세션의 `abiOverride`로 넣는다. 비어 있으면 Android가 정한다.
- "ARM으로 실행"은 교체 설치로 데이터를 지킨다. 위 5의 거절이 오면 아무것도 바꾸지 않고 `REINSTALL_STATUS_DATA_WOULD_BE_ERASED`로 답한다. 설정 앱은 데이터가 지워진다는 확인 창을 띄우고, 사용자가 동의하면 `erase_data`로 다시 요청한다. 에이전트는 APK를 자기 캐시에 복사하고, 앱을 제거하고, 복사본을 설치한다.
- 설치가 끝나면 에이전트가 `primaryCpuAbi`를 다시 읽어, 요청한 ABI가 아니면 성공으로 알리지 않는다.

### 확인하지 못한 것

- Android 17 이미지에서 `SessionParams`에 `abiOverride` 필드가 있는지. 없으면 에이전트 로그에 "this Android's package installer takes no ABI override"가 남고 설치가 거부된다.
- 실제 PC(수동 확인): x86_64와 arm64를 모두 가진 앱을 설치해 `dumpsys package <package>`의 `primaryCpuAbi`가 `x86_64`인지, "ARM으로 실행"을 켜면 `arm64-v8a`로 바뀌고 앱 데이터(로그인, 설정)가 남는지, 끄면 `x86_64`로 돌아오는지 본다. 공유 사용자 ID를 쓰는 앱에서 교체가 거절되는지도 본다. 결과는 이 절에 기록한다.

## R18. 창 관리자(dsa-wm)가 되풀이해 끝난 원인: 렌더러의 장치 손실 abort (NFR-5, INTENT D28)

### 확인한 자료
- 소유자 PC(Intel Arc, Windows 11 26100, DSA 0.1.9)의 `dsa-wm.exe` 크래시 덤프 10개(2026-11-07 10:48 ~ 11-08 01:31 KST). 모두 `0xc0000409`(`FAST_FAIL_FATAL_APP_EXIT`), `ucrtbase!abort`.
- 앞의 6개는 2026-11-06 13:10 UTC에 빌드한 `gfxstream_backend.dll`이고, Graphics test 42222816694의 PDB와 DLL이 맞는다. 뒤의 4개는 cfe0b545의 Graphics test 42336149590의 것이 맞는다(PDB GUID `A1BCDDEF…`).
- `dsa-wm.log`, 같은 시각의 게스트 logcat(`.scratch/guest-crash-1108/all.txt`), 응용 프로그램 이벤트 로그의 `Application Error` 기록.

### 방법
- `cdb -z <덤프> -i <DLL 폴더> -y <PDB 폴더> -lines -c ".ecxr; kn"`로 스택을 풀었다. 덤프에 DLL 이미지가 없어서 앞의 6개는 그 빌드의 DLL을 `-i`로 주어야 풀린다.
- `AbortMessage`의 문자열은 덤프의 힙에 없어서 읽지 못했다. 대신 줄 번호로 소스의 abort 자리를 찾았다.

### 찾은 것
- 세 갈래이고, 모두 Vulkan 장치 손실(`VK_ERROR_DEVICE_LOST`)이다.
  - 6개: `on_vkAcquireImageANDROID`(VkAndroidNativeBuffer.cpp 658)의 `VK_CHECK(vkQueueSubmit)` → `on_DeviceLost` → `GFXSTREAM_ABORT`.
  - 3개: `on_vkCreateFence` → `ExternalFencePool::pop`의 `VK_CHECK(vkGetFenceStatus)` → `on_DeviceLost` → abort.
  - 1개(01:31, Chromium 창이 닫힐 때): 프로세스 정리 스레드의 `vkDestroyInstanceImpl` → `~ExternalFencePool`(VkDecoderInternalStructs.h 57). 장치가 손실되어 `vkDeviceWaitIdle`이 실패하자 `destroyDeviceObjects`가 객체를 남기고 돌아갔고, 풀이 펜스를 쥔 채 소멸자에서 abort했다.
- 생성된 디코더는 게스트 호출이 `VK_ERROR_DEVICE_LOST`를 돌려받을 때마다 `on_DeviceLost`를 부르고, 그것이 abort했다. 그래서 장치 하나를 잃으면 창 관리자와 모든 창이 끝났다.
- 앞의 9개는 정확히 분이 바뀌는 순간(`hh:mm:00`)에 끝났다. 게스트에서 처음 죽은 것은 매번 에이전트의 `RenderThread`(`vkAcquireImageANDROID`)였다. 에이전트의 위젯 렌더러가 시계 위젯을 분마다 GPU로 다시 그린다(`AndroidWidgets.kt`의 `scheduleTick`). 이때 호스트 GPU가 리셋되었다. 시스템 로그에는 TDR 이벤트(4101)가 없었다(드라이버의 엔진 단위 리셋으로 보인다). 리셋 자체의 원인은 덤프로는 알 수 없다.
- gfxstream의 로그(`ERR`, abort 메시지)는 표준 오류로만 나가서, 콘솔이 없는 dsa-wm에서는 사라졌다.

### 결정
- 렌더러 패치 0015와 aemu 패치 0002: 게스트를 섬기는 스레드의 치명적 오류는 그 게스트의 스트림만 끝낸다. 장치 손실은 게스트에 `VK_ERROR_DEVICE_LOST`로 돌려주고, 렌더러 자신의 장치는 다음 작업 전에 새로 만들며 ColorBuffer를 같은 핸들로 다시 만든다. 정리 스레드는 손실된 장치의 객체도 지우고, 펜스 풀 소멸자는 끝내지 않는다.
- 렌더러의 경고와 오류, 치명적 오류, Rust 패닉을 `dsa-wm.log`에 남긴다.

### 확인하지 못한 것
- 실제 GPU 리셋에서의 복구는 실제 PC에서 확인해야 한다(NFR-5의 수동 기준). CI는 lavapipe에서 가짜 장치 손실로만 확인한다.
- 시계 위젯의 분 단위 그리기가 왜 Intel 드라이버의 리셋을 부르는지는 확인하지 못했다.

## R19. GPU 장치를 잃었을 때 SurfaceFlinger와 HWUI가 다시 그리기 (NFR-5, D28)

질문: 호스트 GPU가 리셋되어 렌더러가 게스트에 장치 손실(`VK_ERROR_DEVICE_LOST`, `EGL_CONTEXT_LOST`)을 돌려줄 때, DSA 이미지의 SurfaceFlinger와 HWUI는 지금 어떻게 반응하는가. 다시 시작하지 않고 복구하려면 무엇을 고쳐야 하는가. 게스트의 GLES와 Vulkan 드라이버도 고쳐야 하는가. 2026-11-08에 확인했다.

### 확인한 자료

| 대상 | 버전 |
|---|---|
| Android 16 이미지 입력 | `aosp_cf_x86_64_only_phone-userdebug` 빌드 15581820 (`BP4A.251205.006`, 릴리스 설정 `bp4a`, `clang-r563880c`) |
| Android 17 이미지 입력 | 빌드 16373615 (`CP2A.260605.016`, `cp2a`, `clang-r584948b`) |
| 빌드의 소스 | ci.android.com의 `manifest_15581820.xml`, `manifest_16373615.xml`. `frameworks/native` `fcbde2b`(16)와 `ae266dc`(17), `frameworks/base` `45034f0`와 `94b4c16`, `external/skia` `22f5edb`(16), `external/angle` `ff25cbd`(16) |
| 게스트 Vulkan 드라이버 | DSA가 빌드하는 `vulkan.ranchu.so`: gfxstream `d047a57`, mesa3d `224e91e`의 `src/gfxstream/guest/vulkan_enc` |
| 크래시 기록 | 2026-11-07 소유자 PC(Intel Arc)의 Android 16 이미지 logcat과 tombstone |

target_files에서는 `SYSTEM/build.prop`, `SYSTEM/etc/build_flags.json`, `SYSTEM/etc/aconfig_flags.pb`, `VENDOR/etc/init/init_graphics.vendor.rc`를 읽었다. Android 17 것은 2.3 GB zip 전체를 받지 않고 HTTP Range로 필요한 항목만 꺼냈다. 소스는 해당 커밋을 `--filter=blob:none`과 sparse checkout으로 받아 읽었다. 빌드는 하지 않았다.

### 이 이미지들이 쓰는 경로

- SurfaceFlinger는 스레드를 쓰는 SkiaGL RenderEngine(`skiaglthreaded`)을 쓴다. `debug.renderengine.backend`를 정하는 곳이 없고, `bp4a`와 `cp2a`의 aconfig 값 묶음은 `vulkan_renderengine`과 `graphite_renderengine`을 켜지 않는다. tombstone의 `SkiaGLRenderEngine::flushGL`과 스레드 이름 `RenderEngine`이 이를 보인다.
- HWUI는 `SkiaOpenGLPipeline`을 쓴다. `ro.hwui.use_vulkan`이 비어 있고, `init_graphics.vendor.rc`가 `debug.hwui.renderer`에 넣는 `ro.boot.hardware.guest_hwui_renderer`를 DSA가 주지 않는다.
- 두 GL 경로는 모두 ANGLE(`ro.hardware.egl=angle`)을 지나 DSA의 gfxstream Vulkan 드라이버로, Hyper-V 소켓을 거쳐 호스트 렌더러에 닿는다. 그래서 호스트 장치를 잃으면 게스트에는 Vulkan의 장치 손실로 먼저 오고, GL 쪽에는 ANGLE이 그것을 컨텍스트 손실로 바꾸어 전한다.
- Vulkan RenderEngine(Ganesh, Graphite)과 `SkiaVulkanPipeline`은 지금 쓰이지 않지만, 속성 하나로 켜지므로 같은 복구를 넣었다.

### 2026-11-07의 크래시

호스트 렌더러 프로세스가 끝나 연결이 끊긴 경우다.

- 앱의 RenderThread: `EglManager::beginFrame` → ANGLE `WindowSurfaceVk::prepareSwap` → `vkAcquireImageANDROID` → `VulkanStreamGuest::read`의 `abort()`. 연결에서 응답을 읽지 못하면 드라이버가 프로세스를 끝낸다.
- SurfaceFlinger의 RenderEngine 스레드: `mapExternalTextureBuffer` → `GaneshBackendTexture`의 `LOG_ALWAYS_FATAL("Failed to create a valid texture")`, 또는 `SkiaGLRenderEngine::flushGL` → `eglCreateSyncKHR` → `vkCreateFence`에서 같은 `abort()`.
- SurfaceFlinger가 끝나면 system_server와 함께 프레임워크 전체가 다시 시작하고, 열린 앱이 모두 닫힌다.

### 지금의 반응

| 위치 | 장치 손실에서 하는 일 |
|---|---|
| RenderEngine `drawLayersInternal` 시작 | `LOG_ALWAYS_FATAL_IF(context->isAbandonedOrDeviceLost())` |
| RenderEngine `GaneshBackendTexture` 생성과 `makeImage`/`makeSurface` | 텍스처나 이미지를 만들지 못하면 `LOG_ALWAYS_FATAL` |
| RenderEngine `VulkanInterface::onVkDeviceFault`(Skia의 `fDeviceLostProc`) | 16은 `LOG_ALWAYS_FATAL`, 17은 `LOG_THREAD_STATE_AND_CRASH` |
| RenderEngine `GraphiteVkRenderEngine::flushAndSubmit` | `insertRecording`이나 `submit`이 실패하면 끝낸다 |
| `SkiaGLRenderEngine` | `EGL_CONTEXT_LOST`를 보는 곳이 없다. RenderEngine은 `SurfaceFlinger::init`에서 한 번 만들어지고, 다시 만드는 길이 없다. Vulkan 장치(`VulkanInterface`)는 정적 객체다 |
| HWUI `CanvasContext::draw` 시작 | `LOG_ALWAYS_FATAL("Lost GPU device unexpectedly")` |
| HWUI `EglManager::swapBuffers` | `EGL_BAD_SURFACE`, `EGL_BAD_NATIVE_WINDOW`가 아닌 오류는 모두 `LOG_ALWAYS_FATAL`. `EGL_CONTEXT_LOST`도 여기에 든다 |
| HWUI `EglManager::makeCurrent`(오류를 받지 않는 호출), `damageFrame`, `createSurface` | 실패하면 `LOG_ALWAYS_FATAL` |
| HWUI `VulkanManager`의 장치 손실 콜백 | `LOG_ALWAYS_FATAL` |

복구에 쓸 수 있는 것은 이미 있다.

- HWUI의 `RenderThread::destroyRenderingContext`. `trimMemory`가 `TRIM_MEMORY_BACKGROUND` 이상일 때와 `CacheManager`의 컨텍스트 시한에서 부른다. WebView functor에 컨텍스트가 사라진다고 알리고(`onContextDestroyed`), `setGrContext(nullptr)`가 `RenderState::onContextDestroyed`로 각 창의 레이어와 파이프라인의 EGL/Vulkan surface와 TextureView 이미지를 놓은 뒤 `GrDirectContext`를 버리며, `EglManager::destroy`(`eglTerminate`)나 `VulkanManager`를 놓는다. 다음 `makeCurrent`가 컨텍스트와 surface를 다시 만든다(`SkiaOpenGLPipeline::makeCurrent`의 주석이 trimMemory 뒤의 이 경우를 말한다). display list는 남는다.
- HWUI의 `SyncResult::UIRedrawRequired`. 동기화 결과에 이 비트가 있으면 Java의 `ThreadedRenderer`가 `ViewRootImpl.invalidate()`를 불러 UI 스레드가 창 전체를 다시 그린다.
- Skia의 `GrDirectContext::abandonContext()`. GPU API를 부르지 않고 컨텍스트를 버리며, 감싼 텍스처의 release proc은 이때 부른다. Vulkan에서는 Skia가 `VK_ERROR_DEVICE_LOST`를 보면 스스로 컨텍스트를 버린다(`abandoned()`가 참). GL에서는 장치 손실을 보지 못한다. `GrGpu::isDeviceLost()`의 기본값이 거짓이고 `GrGLGpu`가 바꾸지 않는다.

### ANGLE과 libEGL이 손실을 전하는 방법

- ANGLE Vulkan 백엔드: `VK_ERROR_DEVICE_LOST`를 받으면 `DisplayVk::handleError` → `Renderer::notifyDeviceLost` → `DisplayState::notifyDeviceLost`가 디스플레이의 모든 컨텍스트를 잃은 것으로 표시한다(`UnknownContextReset`). 그 뒤 GL 호출은 아무것도 하지 않고, EGL 호출 대부분이 검증 단계(`ValidateDisplay`)에서 `EGL_CONTEXT_LOST`로 실패한다. `eglDestroyContext`와 `eglDestroySurface`도 실패한다. `eglMakeCurrent(NO_CONTEXT)`와 `eglTerminate`만 된다.
- ANGLE은 잃은 Vulkan 디스플레이를 되살리지 못한다(`DisplayVk::restoreLostDevice`가 `EGL_BAD_DISPLAY`). 복구는 컨텍스트를 놓고 `eglTerminate`한 뒤 `eglInitialize`로 새 `Renderer`(새 `VkInstance`와 `VkDevice`)를 만드는 것뿐이다. `eglTerminate`는 현재로 쓰이는 컨텍스트가 있으면 미뤄진다. 손실을 처리할 때 ANGLE은 큐가 비기를 기다리고, 진행 중인 펜스마다 `vkWaitForFences`로 기다린다.
- 반응 알림 전략을 정하지 않은 컨텍스트에서 `glGetGraphicsResetStatus`는 언제나 `GL_NO_ERROR`를 돌려준다. 그래서 GL 쪽 손실은 EGL로 묻는다. `eglQueryContext`가 `EGL_CONTEXT_LOST`로 실패하는지가 가장 싸다.
- ANGLE은 EGL 객체 ID를 지울 때 돌려받아 다시 쓴다(`HandleAllocator`). GL 이름도 컨텍스트마다 처음부터 다시 매긴다. 잃은 디스플레이를 다시 초기화한 뒤에 옛 텍스처의 release proc이 `eglDestroyImageKHR`나 `glDeleteTextures`를 부르면, 새로 만든 같은 번호의 객체를 지울 수 있다. 그래서 옛 컨텍스트가 만든 것은 모두 `eglTerminate` 전에 놓아야 한다.
- libEGL(`frameworks/native/opengl/libs/EGL`)은 `eglInitialize`와 `eglTerminate`를 센다. 드라이버의 디스플레이는 셈이 0이 될 때만 terminate한다. 한 프로세스에서 HWUI 말고도 디스플레이를 쥔 사용자가 있으면(WebView의 GPU 스레드, HWUI의 비트맵 업로더) HWUI의 `eglTerminate`는 드라이버에 닿지 않고, 디스플레이는 모두에게 잃은 채로 남는다. 또 드라이버의 `eglInitialize`가 실패해도 libEGL의 `eglInitialize`는 `EGL_TRUE`를 돌려준다.

### 게스트 드라이버

- ANGLE(`libEGL_angle.so`, `libGLESv2_angle.so`)은 위처럼 손실을 표준 오류로 전하고, 다시 초기화하면 새 장치를 만든다. 고칠 것이 없다.
- gfxstream 게스트 Vulkan 드라이버는 호스트의 결과를 그대로 돌려준다. 비동기 제출(`vkQueueSubmitAsyncGOOGLE`)은 `VK_SUCCESS`를 돌려주고, 손실은 펜스와 대기(`vkWaitForFences`, `vkGetFenceStatus`, `vkGetFenceFdKHR`의 `VK_ERROR_DEVICE_LOST`)에서 드러난다. 표준이 허용하는 동작이다. 드라이버가 스스로 끝내는 곳은 연결에서 응답을 읽지 못할 때(`VulkanStreamGuest::read`의 `abort()`)뿐이다.
- 그래서 장치 손실에서는 게스트 드라이버를 고치지 않는다. 대신 호스트 렌더러가 지켜야 할 것이 있다. R18의 렌더러 패치 0015는 장치 손실을 게스트에 `VK_ERROR_DEVICE_LOST`로 돌려주고 ColorBuffer를 같은 핸들로 다시 만든다. 아래 가운데 나머지는 PC에서 확인한다.
  - 장치를 잃어도 게스트 프로세스마다의 연결을 끊지 않고, 모든 호출에 답한다.
  - 잃은 객체에 대한 호출, 특히 `vkQueueWaitIdle`, `vkWaitForFences`, `vkGetFenceStatus`, `vkAcquireImageANDROID`에는 곧바로 `VK_ERROR_DEVICE_LOST`를 돌려준다. 잃은 작업의 sync fd와 펜스는 신호한다. ANGLE이 손실을 처리하며 이것들을 기다린다.
  - 잃은 객체의 `vkDestroy*`와 `vkFree*`를 받아들인다.
  - 새 장치가 준비되기 전의 `vkCreateInstance`, `vkCreateDevice`에는 오류를 돌려주고, 준비된 뒤에는 새 장치를 준다.
  - gralloc 버퍼(color buffer)의 핸들은 새 장치에서도 다시 가져올 수 있어야 한다. 내용은 잃어도 된다. 게스트가 다시 그린다.
- 스트림이 끝나는 경우는 다르다. 렌더러가 게스트의 치명적 오류로 그 스트림을 끝내거나(R18의 패치 0015), 렌더러 프로세스가 끝나 다시 뜰 때(D29) 게스트 드라이버는 `VulkanStreamGuest::read`에서 프로세스를 끝냈다. 그 프로세스가 SurfaceFlinger면 프레임워크가 다시 시작한다. 그래서 DSA가 빌드하는 게스트 Vulkan 드라이버(`vulkan.ranchu.so`, `dsa/graphics/patches/guest/`)를 고쳤다.
  - 끊긴 스트림은 잃은 것으로 친다(`dsa/graphics/include/dsa_lost_stream.h`). 그 뒤로는 아무것도 보내지 않고, 읽기는 0을 준다(핸들도 개수도 없다). 생성된 인코더는 `VkResult`를 돌려주는 106개 호출 모두에서 결과를 `VK_ERROR_DEVICE_LOST`로 바꾼다. 잃은 스트림은 렌더러가 기다릴 순번(seqno)을 받지 않는다. 쓰기 버퍼를 얻지 못해도 널 포인터로 쓰지 않는다.
  - ANGLE은 이것을 장치 손실로 받아 디스플레이를 잃은 것으로 표시하고, SurfaceFlinger와 HWUI는 위의 패치대로 컨텍스트를 놓고 `eglInitialize`로 새로 만든다. ANGLE은 고치지 않는다.
  - 새로 만들 때의 인스턴스 수준 호출(`vkCreateInstance`와 그 앞의 열거)이 처음으로 오면 프로세스가 새 세대를 시작한다. 다시 뜬 렌더러는 이 프로세스를 모르므로 프로세스를 다시 등록하고(process pipe와 puid, gfxstream의 `renderControlResetProcess`), 순번을 0부터 다시 센다. 스트림을 잃은 스레드는 옛 세대이면 다시 연결한다. 렌더러가 아직 답하지 않으면 잃은 연결을 그대로 두고(호출은 계속 장치 손실) 250 ms마다 다시 시도하며, 인스턴스 만들기는 `VK_ERROR_INITIALIZATION_FAILED`로 실패해 HWUI와 SurfaceFlinger가 나중에 다시 시도한다.
  - GLES 쪽은 ANGLE이 Vulkan 위에서 하므로 gfxstream의 GLES 에뮬레이션 라이브러리(`libEGL_emulation`, `libOpenglSystemCommon.so`의 `HostConnection`)는 이 경로에 없다. 공개 빌드에서 오는 게스트 그래픽 라이브러리는 바꾸지 않으므로 Framework build에 더할 것도 없다.
  - 확인하지 못한 것: 실제로 렌더러를 끝냈다가 다시 띄웠을 때의 동작. 다시 뜬 렌더러가 옛 프로세스의 ColorBuffer를 모르므로 앱 버퍼를 다시 가져오는 일은 렌더러 쪽(D29)이 버퍼를 다시 만들 수 있어야 된다.

### 결정

SurfaceFlinger(RenderEngine 포함), HWUI, libEGL을 고친다. 패치는 `dsa/guest/framework/patches/<project>/<android>/`에 있고 16과 17에 각각 맞췄다. 두 렌더러가 따르는 정책은 하나의 헤더(`DeviceLossRecovery.h`)로 두 패치에 같이 들어가고, 저장소에는 그 원본과 C++ 시험이 있다. 손실은 한 번만 처리하고, 다시 만들기가 실패하면 50 ms에서 1.6 s까지 늘려 가며 다시 시도하고, 포기하지 않는다. 성공할 때마다 리셋 수를 센다.

- `frameworks/native` 0001(RenderEngine): GPU를 쓰기 전마다 손실을 확인한다(Skia의 컨텍스트, GL은 EGL 디스플레이). 손실이면 텍스처와 Skia 컨텍스트를 옛 디스플레이가 있을 때 놓고, EGL 디스플레이를 terminate와 initialize로 다시 만들거나(GL) Vulkan 장치를 새로 만들고(Vk), 컨텍스트를 다시 만들고, SurfaceFlinger가 매핑해 둔 버퍼를 모두 다시 가져온다. 호스트가 아직 답하지 않으면 RenderEngine 스레드에서 10초까지 기다린다. 잃은 장치에서 그린 프레임은 펜스 대신 `DEAD_OBJECT`를 돌려준다. 위 표의 abort는 장치 손실일 때 경고로 바뀐다. `getDeviceResetCount()`와 리스너로 SurfaceFlinger에 알린다.
- `frameworks/native` 0002(SurfaceFlinger): 리셋 수가 바뀌면 각 디스플레이의 client composition 캐시와 planner의 평탄화한 레이어를 버리고 전체를 다시 합성한다. 그리고 `debug.dsa.gpu.resets`를 바꾼다. 같은 GPU에서 다른 프로세스의 장치도 잃었기 때문이다. 이 속성은 SurfaceFlinger가 처음 시작할 때 만든다.
- `frameworks/native` 0003(libEGL): 셈이 0이 아니어도, 드라이버의 디스플레이가 잃은 상태이거나 앞선 초기화가 실패했으면 `eglInitialize`가 드라이버의 디스플레이를 terminate하고 다시 초기화한다. 그 디스플레이에서 만든 객체는 `eglTerminate` 뒤처럼 거절한다.
- `frameworks/base` 0001(HWUI): 창을 그리기 전마다(`CanvasContext::makeCurrent`) 손실을 확인한다. 손실이면 `GrDirectContext`를 버리고 `destroyRenderingContext`로 EGL/Vulkan 컨텍스트와 창들의 surface를 놓는다. 호스트가 답하는지 버리는 컨텍스트로 먼저 시험해 보고 다시 만든다. 기다리는 동안 RenderThread를 막지 않고 다음 시도를 큐에 넣는다. 다시 만들면 창마다 마지막 display list로 전체를 다시 그리고, 다음 동기화에서 UI 스레드에 다시 그리기를 요청한다(`UIRedrawRequired`). `debug.dsa.gpu.resets`가 바뀌어도 같은 일을 한다. 그래서 아무것도 그리지 않던 창도 다시 그려진다. 컨텍스트가 없는 동안 레이어, TextureView 프레임, readback, 하드웨어 비트맵 업로드는 기다리거나 실패로 답하고 앱을 끝내지 않는다.
- GL이나 Vulkan을 직접 쓰는 앱은 ANGLE과 드라이버가 주는 표준 오류(`EGL_CONTEXT_LOST`, `GL_CONTEXT_LOST`, `VK_ERROR_DEVICE_LOST`)를 받는다. 다시 초기화하면 libEGL 0003 덕분에 새 장치를 얻는다.
- 이미지: `make-image.py --framework`가 Framework build의 `surfaceflinger`, `libhwui.so`, `libEGL.so`로 빌드의 파일을 바꾼다. 같은 빌드 번호와 아키텍처에서 만든 것만 받는다. SurfaceFlinger가 `debug_prop`을 쓸 수 있게 하는 규칙을 더하고(`sepolicy/gpu-reset.cil`), `image.json`의 `framework`에 각 파일의 SHA-256을 적는다. `check-image.py`가 이미지 안의 파일과 그 해시를 대조한다.

### 빌드 설계

R16의 번역기 빌드와 같은 방법이다. 받기 스크립트(`fetch-source.py`)와 러너 정리(`free-disk.sh`)는 그대로 함께 쓴다.

- 잠금 파일 `dsa/guest/framework/framework-lock.json`: 버전마다 이미지의 빌드 번호와 대상, 그 빌드의 매니페스트(URL과 SHA-256), 릴리스 설정, Clang과 Rust 판, 받을 프로젝트(16은 99개, 17은 98개). 모든 커밋은 그 빌드의 매니페스트에서 왔다. 워크플로가 매번 매니페스트를 받아 대조한다(`framework_lock.py check-manifest`). 이미지와 같은 소스에서 빌드해야, 바꾼 파일이 이미지에 남는 공개 빌드의 라이브러리와 맞는다.
- 프로젝트 목록은 빌드 파일만 받아 정적으로 찾았다(R16과 같은 방법). `surfaceflinger`, `libhwui`, `libEGL`의 의존을 Android.bp에서 따라가, 정의가 없는 모듈이 이 빌드가 만들지 않는 변형(host musl, Windows, NDK 등)이나 APEX 스텁만 남을 때까지 프로젝트를 더했다. 모두 소스에서 빌드한다. 이미지의 라이브러리를 prebuilt로 링크하지 않는 것은, AIDL과 aconfig가 만든 헤더를 어차피 생성해야 하고 정적 라이브러리(Skia, perfetto, RenderEngine)는 소스가 있어야 하기 때문이다.
  - Skia와 코덱(webp, png, jpeg-turbo, giflib, freetype, harfbuzz, expat, dng_sdk, piex, wuffs, libjxl, libultrahdr, image_io, XMP, brotli, libyuv), Skia의 Rust FFI와 AVIF(`crabbyavif`, `cxx`).
  - perfetto 클라이언트, protobuf와 abseil(호스트 aprotoc와 기기용 lite), boringssl, zstd, lzma, pcre, selinux.
  - `libhwui`가 `android_graphics_jni` → `libmediandk`로 미디어 스택을 끌어온다(`frameworks/av` 39개 폴더, minikin, icu, sonivox, speex, libogg, pdfium).
  - AIDL/HIDL HAL(`hardware/interfaces` 29개 폴더 등), aidl, hidl-gen, sysprop, aconfig와 그 Rust crate 약 96개.
  - Rust 툴체인(16은 1.88.0, 17은 1.93.1)이 기기와 호스트 모두에 필요하다. Java는 빌드하지 않는다.
- 제품: `module_common.mk`와 `core_64_bit_only.mk`에서 시작한 `dsa_framework`. 보드는 Cuttlefish의 `vsoc_x86_64_only`(silvermont)와 `vsoc_arm64_only`(armv8-a, cortex-a53)를 따른다. 세 모듈의 Android.bp는 제품 변수와 Soong config 변수를 읽지 않으므로, 플래그는 빌드 자신의 릴리스 설정이 정한다. `lunch dsa_framework-<release>-userdebug`.
- 빌드(`.github/scripts/framework/build.sh`): 패치를 적용하고(`apply-patches.py`, 정확히 적용되지 않으면 멈춘다) 세 설치 경로만 빌드한다. 환경 변수와 ccache는 번역기 빌드와 같다. 번역기 빌드의 실행에서 배운 대로 unbundled 빌드(`TARGET_BUILD_UNBUNDLED`)로 하고, dexpreopt를 끄고, 이 빌드가 쓰지 않으면서 트리에 없는 프로젝트를 찾는 APEX와 boot jar 모듈의 Android.bp(`bionic/apex`, `art/build`의 `apex`, `boot`, `sdk`, 전원 HAL의 APEX, `libapexsupport`의 시험)를 체크아웃 뒤 지운다(잠금의 `exclude`). ccache는 빌드마다 2 GB까지 GitHub 캐시에 둔다(넷이면 8 GB). R45에서 실행의 artifact로 옮겼다.
- 워크플로 `framework.yml`("Framework build"): 먼저 잠금과 매니페스트를 대조하고, 패치가 받은 소스에 적용되는지 패치가 바꾸는 폴더만 받아 확인한다. 그다음 Android 판 2개와 아키텍처 2개로 4개 작업을 돌려 `framework-<android>-<arch>-<version>` artifact를 남긴다. `<version>`은 Android 판과 잠금과 패치의 해시다. 이미지 배포는 develop에서 성공한 가장 최근 실행 중 지금의 version을 가진 artifact를 찾아 쓴다.

### 단계별 예상 (실측 전, 작업 하나)

| 단계 | 디스크 | 시간 |
|---|---|---|
| 러너 정리 | 여유 약 45 GB 이상 | 2 ~ 4분 |
| 소스 받기(98 ~ 99개) | 약 9 ~ 12 GB(prebuilt 약 7 ~ 8 GB, 소스 약 1.5 ~ 2.5 GB) | 10 ~ 25분 |
| 패치와 Soong 분석 | `out/` 1 ~ 3 GB, RAM 6 ~ 12 GB | 10 ~ 25분 |
| 컴파일(C/C++ 소스 약 4,600 ~ 4,700개와 perfetto 약 600개, 생성 코드, 호스트 도구, Rust 약 140개 모듈) | `out/` 15 ~ 30 GB, ccache 2 GB | 처음 1.5 ~ 3시간, ccache가 차면 30 ~ 60분 |
| 모으기와 올리기 | 세 파일 약 25 MB | 1분 |

최대 사용량은 약 30 ~ 45 GB다. 처음 실행이 시간을 넘어도 ccache가 남아 다음 실행이 이어 간다.

### 첫 실행(run 42402220551, 네 작업)과 고친 것

네 작업(16과 17, x86_64와 arm64)이 모두 같은 곳에서 멈추었다. 러너 정리, 소스 받기, 패치 적용, 제품 설정, `soong_build` 빌드는 통과했고, Soong이 Android.bp 파일을 읽는 단계가 1초 만에 끝났다. 네 작업의 `error.log`, `soong.log`, `verbose.log.gz`에 있는 오류는 하나다.

```
error: prebuilts/sdk/Android.bp:105:1: module "sdk": no api file found under "prebuilts/sdk"
```

x86_64 작업이 9 ~ 10분 만에 끝난 것도 같은 오류다. 작업 사이의 시간 차이는 소스 받기 시간이다.

- 원인: 잠금이 `prebuilts/sdk`에서 `Android.bp`와 판마다의 `finalized-flags.txt`만 받았다. 그 `Android.bp`의 `sdk`(`prebuilt_apis`)는 파일을 읽는 순간(load hook) 판마다의 API 파일(`<판>/<범위>/api/*.txt`)을 찾고, 하나도 없으면 오류를 낸다(`build/soong/java/prebuilt_apis.go`의 `prebuiltApiFiles`). `ALLOW_MISSING_DEPENDENCIES`는 이것을 덮지 않는다. 이 오류는 파일을 읽는 단계에서 나므로, 그 뒤 단계(의존 해석, 빌드 동작 만들기)의 오류는 이번 로그에 없다.
- 이 프로젝트에서 빌드가 쓰는 것은 확정된 플래그 목록뿐이다. aconfig는 `finalized_flags_record.json`을 소스로 넣고(`build/make/tools/aconfig/aconfig`), 그 genrule이 `//prebuilts/sdk:finalized-api-flags`를 읽는다. `build/soong/aconfig`의 `all_aconfig_declarations`는 `:latest-finalized-flags`를 읽는다. API 파일과 jar는 이 빌드가 쓰지 않는다.
- 고친 것: API 파일을 받는 대신 `Android.bp`를 받지 않고, `build.sh`가 그 자리에 대역(`.github/scripts/framework/stand-ins/common/prebuilts/sdk/Android.bp`)을 둔다. 대역에는 원래 파일의 라이선스와 `finalized-api-flags`, `latest-finalized-flags`가 그대로 있고 `prebuilt_apis`는 없다. 잠금은 `/NOTICE`와 `/*/finalized-flags.txt`를 받는다. 체크아웃에 진짜 `Android.bp`가 있으면 `build.sh`가 멈춘다.
- 이것으로 분석이 멈추지 않는다고 보는 근거: 번역기 트리에는 `prebuilts/sdk`가 아예 없었는데 분석이 통과했다(R16의 여섯 번째 실행). Java 모듈의 SDK 의존은 SDK jar가 없으면 `ALLOW_MISSING_DEPENDENCIES`에서 누락으로 처리된다(`build/soong/java/sdk.go`의 `toPrebuilt`).
- 앞을 내다보고 고친 것: R16의 일곱 번째 실행처럼 Soong은 모든 `python_binary_host`에 `libsqlite`와 `aprotoc`를 붙인다. 이 빌드도 `gensyscalls` 같은 Python 도구로 `libc`의 소스를 만든다. 트리에 `libsqlite`가 없으므로(`toolchain/pgo-profiles`의 같은 이름은 자기 namespace 안의 `fdo_profile`이다) 제품 폴더에 빈 호스트 `libsqlite`를 둔다(`device/hosttools`). `aprotoc`는 대역을 두지 않는다. 트리에 `external/protobuf`가 있어 진짜가 정의되어 있고, 대역은 이름이 겹친다. SurfaceFlinger와 perfetto의 `.proto` 소스가 어차피 진짜를 쓴다.

번역기 트리에 없던 모듈 형식도 살폈다. 잠금과 같은 부분 체크아웃 규칙으로 빌드 파일만 받은 사본에서, 트리의 Android.bp(16은 2,264개, 17은 2,684개)가 쓰는 모듈 형식을 번역기 트리의 것과 비교했다. 새로 있는 위험한 형식은 `frameworks/base`의 Java와 API 모듈이다(`combined_apis`, `java_sdk_library`, `system_java_library`, `non_updatable_exportable_droidstubs`, `java_genrule_combiner`, `platform_compat_config`, `*_mock_init`). 이번 실행에서 파일을 읽는 단계는 이것들 모두 통과했다. 그 뒤 단계는 아직 돌지 않았다.

- `libs/hwui`와 `core/java`의 Android.bp는 빌드에 필요한 모듈(`libhwui`, `libpowermanager_aidl` 등)을 함께 가지므로 뺄 수 없다.
- `services`, `services/core`, `api`의 Android.bp는 빌드에 필요한 모듈이 없다. 하지만 빌드에 필요한 파일(`services/backup`, `display/feature`의 aconfig 선언)과 `frameworks/base/Android.bp`가 그 모듈 이름을 쓰고, `api`에는 Soong 플러그인(`soong-api`)이 있다. 지우면 누락이 더 늘 뿐이라 두었다.
- 빌드가 쓰지 않는 Java 전용 시험 파일(`frameworks/native/opengl/tests`의 앱 7개, `libnativehelper/tests_mts`, `system/tools/hidl/test`의 Java 시험 3개)은 번역기 트리에도 있던 형식(`android_app`, `android_test`, `java_library`)뿐이라 두었다.

다음 실행에서 분석의 뒤 단계가 처음으로 돈다. 그 단계의 오류(패닉이나 의존 누락이 아닌 검사)는 그 로그에서 고친다.

### 두 번째 실행(run 42405466107, 네 작업)과 고친 것

`prebuilts/sdk` 대역으로 파일 읽기를 지나, 네 작업 모두 분석이 끝까지 돌았다(`[100% 248/248]`). 그 뒤 의존 누락으로 넘어가지 않는 오류에서 멈추었다. 패닉은 없었다. 네 작업의 `error.log`와 `verbose.log.gz`에 있는 서로 다른 오류는 둘이다.

| 오류 | 작업 |
|---|---|
| `frameworks/base/core/java/Android.bp:635:9: module "android.security.rkp_aidl_interface": srcs: No sources provided in` | 16 arm64, 16 x86_64 |
| `external/libultrahdr/Android.bp:15:1: "//external/libultrahdr" depends on undefined module "adobe_hdr_gain_map_license"` | 16 x86_64, 17 arm64, 17 x86_64 |

- `aidl_interface`는 `srcs`가 가리키는 파일이 하나도 없으면 오류를 낸다(`system/tools/aidl/build/aidl_interface.go`의 `getPaths`). 이름만 적은 파일은 `ALLOW_MISSING_DEPENDENCIES`에서 경로가 남아 지나가지만, 글로브(`android/security/rkp/*.aidl`)는 맞는 파일이 없으면 빈 목록이 된다. `core/java/Android.bp`는 `core/java/android/os` 등이 cone에 있어 조상 폴더의 파일로 들어오는데, 그 안의 다른 모듈의 소스 폴더는 받지 않았다.
- 패키지의 기본 라이선스(`default_applicable_licenses`)는 모듈의 의존과 달리 없으면 오류다. `adobe_hdr_gain_map_license`는 `external/libultrahdr/adobe-hdr-gain-map-license/Android.bp`에 있는데, cone이 `lib/include`와 `lib/src`만 받았다.
- 16 arm64에 라이선스 오류가 없고 17에 rkp 오류가 없는 것은 오류가 없어서가 아니다. 두 판 모두 같은 모듈과 같은 cone을 가지므로 둘 다 고친다.

빌드 파일만 받은 사본에서 같은 종류를 모두 찾았다(트리의 모든 Android.bp를 문자열과 주석을 구분해 읽었다).

- 트리에 없는 라이선스: `adobe_hdr_gain_map_license` 하나뿐이다. `license_kinds`와 `team`(`default_team`)은 모두 트리에 있다.
- 받은 폴더 밖을 가리키는 글로브만 `srcs`로 가진 모듈 중 빈 목록이 오류인 것은 `aidl_interface` 셋이다. `android.security.rkp_aidl`(16, 17), `frameworks/base/media`의 `soundtrigger_middleware-aidl`(16, 17)과 `audio-aidl`(17). 나머지(`filegroup`, Java 모듈, `cc_defaults`)는 빈 글로브를 오류로 치지 않는다. 미디어의 둘은 이번 로그에 없었다. 같은 형식이고 폴더가 작아(`.aidl` 4 ~ 12개) 함께 받는다.

고친 것: `frameworks/base`의 cone에 `core/java/android/security/rkp`, `media/aidl/android/media/soundtrigger_middleware`, (17은) `media/aidl/android/media/audio`를 더했고, `external/libultrahdr`의 cone에 `adobe-hdr-gain-map-license`를 더했다. 새 폴더와 그 조상 폴더에는 다른 Android.bp가 없다. 받을 소스가 작으므로 `core/java/Android.bp`를 대역으로 나누지 않았다. 대역은 그 파일이 바뀔 때마다 따로 맞춰야 한다. (세 번째 실행 뒤 이 판단을 바꾸었다. 아래 절을 본다.)

### 세 번째 실행(run 42407626974, 네 작업)과 고친 것

같은 종류의 오류가 한 번에 하나씩 드러나 실행마다 하나씩 고치게 되었으므로, 이번에는 트리 전체를 정적으로 훑었다. 네 작업의 오류는 다음과 같다.

| 오류 | 작업 |
|---|---|
| `frameworks/av/services/mediaresourcemanager/Android.bp:50:9: module "resourceobserver_aidl_interface_interface": srcs: No sources for a previous version in aidl_api/resourceobserver_aidl_interface/1` (그리고 같은 모듈의 `No sources provided in aidl_api/resourceobserver_aidl_interface/1`) | 16 arm64, 16 x86_64, 17 arm64 |
| `internal error: panic in GenerateBuildActions for module "framework-javastream-protos"` (`runtime error: index out of range [0] with length 0`, `build/soong/genrule/genrule.go`의 `AndroidMk`) | 17 x86_64 |

- 첫째: 고정된(frozen) 판이 있는 `aidl_interface`는 판마다 `aidl_api/<이름>/<판>`의 파일을 소스로 쓰고, 그 폴더가 비면 오류다. cone이 `services/mediaresourcemanager/aidl`만 받았다.
- 둘째: `gensrcs`는 입력 파일마다 출력을 하나 만든다. 입력이 하나도 없으면 출력 목록이 비고, `AndroidMk`가 그 첫 원소를 읽다 패닉한다. `framework-javastream-protos`(`frameworks/base/ProtoLibraries.bp`, 루트 `Android.bp`의 `build = [...]`로 읽힘)의 입력은 받지 않은 `core/proto/**/*.proto` 글로브와 트리에 없는 모듈이다. 패닉은 분석 전체를 끝내므로, 다른 세 작업은 그보다 앞의 오류에서 멈추었을 뿐 같은 패닉을 안고 있다.

방법: 잠금의 프로젝트마다 고정한 커밋의 파일 목록을 받았다(`git fetch --depth=1 --filter=blob:none`, 블롭 없이 트리만, 187개 커밋). 잠금의 cone, patterns, `exclude`로 체크아웃을 흉내 내고(16은 약 14만, 17은 약 16만 파일), 그 안의 빌드 파일(`build = [...]`로 읽히는 `.bp` 포함, 16은 2,265개, 17은 2,685개)을 문자열과 주석을 구분해 읽어 다음을 확인했다.

1. `aidl_interface`(16과 17 모두 약 100개): 글로브만으로 된 `srcs`가 받은 파일과 맞는가, `srcs`가 모듈이면 그 모듈이 파일을 내는가, `versions`와 `versions_with_info`의 판마다 `aidl_api/<이름>/<판>`에 `.aidl`이 있는가(48개 판), 고정 판이 있는 안정 인터페이스에 `aidl_api/<이름>/current`가 있는가, `imports`의 모듈이 트리에 있는가. 이름을 적은 파일은 없어도 `ALLOW_MISSING_DEPENDENCIES`에서 경로가 남으므로(`build/soong/android/paths.go`의 `expandOneSrcPath`가 오류를 의존 누락으로 바꾼다) 빈 목록이 되지 않는다.
2. `gensrcs`: `srcs`가 파일 하나라도 내는가. `:모듈`은 그 모듈이 파일을 내는지 따라간다.
3. 패키지의 기본 라이선스가 트리에 있는가.

찾은 것은 위의 둘과, 같은 패닉을 낼 `framework-cppstream-protos`다(`jemalloc`의 시험용 `gensrcs` 넷은 이름을 적은 파일이라 해당하지 않는다). 다른 판 폴더, 가져오는 모듈, 라이선스는 모두 맞았다.

고친 것:

- `frameworks/av`의 cone에 `services/mediaresourcemanager/aidl_api`를 더했다.
- `frameworks/base`의 Java 쪽 빌드 파일은 대역으로 바꾼다. 소스를 하나씩 더 받는 대신, 네이티브 빌드가 쓰지 않는 Java, API, proto 모듈을 트리에서 뺀다. 잠금이 `frameworks/base`의 `Android.bp`, `api/Android.bp`, `core/java/Android.bp`, `libs/hwui/Android.bp`, `media/Android.bp`, `services/Android.bp`, `services/core/Android.bp`를 `exclude`로 지우고, `build.sh`가 `.github/scripts/framework/stand-ins/`(판에 공통인 `common/`과 판마다의 `android16/`, `android17/`)의 대역을 그 자리에 둔다. 체크아웃에 대역의 자리에 해당하는 파일이 있으면 `build.sh`가 멈춘다. `prebuilts/sdk`의 대역도 이 폴더로 옮겼다.
  - 루트 `Android.bp`: 패키지와 라이선스(`frameworks_base_license`, `frameworks/base`의 여러 빌드 파일이 기본 라이선스로 쓴다)만 두고, `build = [...]`에는 `AconfigFlags.bp`만 남긴다. `ProtoLibraries.bp`, `TestProtoLibraries.bp`, `Ravenwood.bp`는 읽히지 않는다. 세 라이브러리가 닿는 모듈은 원래 파일에 없다.
  - `core/java/Android.bp`: 패키지, 세 라이브러리가 닿는 모듈(`libpowermanager_aidl`, `android.os.hintmanager_aidl`, `process_info_service_aidl` 등), 트리의 다른 빌드 파일이 이름으로 부르는 Java가 아닌 모듈(`frameworks/native/libs/binder`의 `activity_manager_*_aidl` 파일 그룹, `hardware/interfaces/media/c2`가 헤더로 쓰는 `HardwareBuffer_aidl`, `libincremental_aidl-cpp` 등), 그리고 그것들이 다시 부르는 같은 파일의 모듈만 둔다. 패키지를 포함해 16은 68개 블록 중 13개, 17은 84개 중 15개다.
  - `libs/hwui/Android.bp`: 원래 파일에서 Java 라이브러리 `framework-graphics`(`java_sdk_library`)와 그 파일 그룹 둘만 뺐다. 그 모듈은 prebuilt SDK와 프레임워크 소스로 API 스텁을 만드는데, 둘 다 트리에 없다. `libhwui`를 포함한 나머지 블록은 그대로다.
  - `api`, `media`, `services`, `services/core`의 `Android.bp`는 대역 없이 뺀다. 세 라이브러리가 닿는 모듈이 없다. 거기서 정의한 기본값(`platform_service_defaults` 등)을 남은 파일이 쓰지만, 없는 기본값은 의존 누락으로 처리된다. 지금 트리에도 없는 기본값을 부르는 곳이 41곳 있는데 세 번째 실행의 의존 해석 단계가 통과했다. `api/Android.bp`의 `soong_config_module_type`을 가져오는 파일은 `api/StubLibraries.bp`와 `services/Android.bp`뿐이고, 둘 다 함께 빠진다.
  - 대역의 블록은 고정한 커밋의 파일에서 그대로 잘라 냈다. 판마다 다른 파일은 판마다 따로 둔다.
- 앞의 실행에서 더한 `core/java/android/security/rkp`와 미디어의 AIDL 폴더 둘은 그 모듈이 대역에서 빠지므로 cone에서 다시 뺐다.

대역을 둔 뒤 같은 훑기를 다시 돌려, 위의 세 항목에서 걸리는 것이 없음을 확인했다. 대역 뒤 트리에 남은 모듈 형식 중 번역기 트리에 없던 Java 쪽 형식은 `external/perfetto`의 `android_library`와 시험 도우미 앱(`android_test_helper_app`)뿐이다.

이 훑기가 보지 못하는 것: 빌드 동작을 만드는 단계(`GenerateBuildActions`)는 어느 실행에서도 끝까지 돈 적이 없다. 그 단계의 다른 모듈 형식의 검사나 패닉은 다음 실행이 처음으로 보인다.

### 네 번째 실행(run 42410302598, 네 작업)과 고친 것

Soong 분석이 네 작업 모두 끝까지 돌았다(`GenerateBuildActions` 포함). 그다음 ninja가 컴파일을 하나도 시작하기 전에 멈추었다.

```
ninja: 'out/host/linux-x86/bin/protoc-gen-rust', needed by 'out/soong/.intermediates/build/make/tools/aconfig/aconfig_protos/libaconfig_rust_proto/linux_glibc_x86_64_source/aconfig.rs', missing and no known rule to make it
```

17의 두 작업은 같은 자리에서 `protoc-gen-rs`다. aconfig의 Rust protobuf 코드를 만드는 플러그인이다. Soong은 이 플러그인을 의존이 아니라 설치 경로로 부른다(`build/soong/rust/protobuf.go`의 `HostToolPath(ctx, "protoc-gen-rs")`). 그래서 트리에 그 모듈이 없어도 의존 누락이 되지 않고, ninja에서 만들 규칙이 없는 파일이 된다. ninja는 이런 파일 하나에서 멈추므로 같은 종류의 다른 파일은 로그에 없다. 그래서 같은 종류를 모두 정적으로 찾았다.

1. 경로로 부르는 호스트 도구: 체크아웃 안의 Go 코드에서 `HostToolPath`, `HostBinToolVariable`, `HostJavaToolPath` 등이 부르는 도구 이름을 모두 모아, 트리에 그 이름의 모듈이 없는 것을 골랐다. Java, APEX, 파일 시스템, dexpreopt에만 쓰이는 것(`d8`, `r8`, `metalava`, `apexer`, `avbtool` 등)을 빼면 16은 `protoc-gen-rust`, `grpc_rust_plugin`, `llvm-rs-cc`, `stg`, `stgdiff`, `xmllint`, `assemble_vintf`, `sqlite3_noicu`, 17은 `protoc-gen-rs`, `grpc_rust_plugin`, `llvm-rs-cc`, `stg`, `stgdiff`, `sqlite3_noicu`가 남는다. 이 빌드가 쓰는 것은 protobuf 플러그인뿐이다. `grpc_rust_plugin`은 gRPC proto에만, `llvm-rs-cc`는 RenderScript에만, `stg`와 `stgdiff`는 NDK ABI 검사에만, `sqlite3_noicu`는 compliance 데이터베이스에만 쓰인다. 묶음 안에 `prebuilt_etc_xml`도 `vintf_fragment`도 없으므로 `xmllint`와 `assemble_vintf`도 쓰이지 않는다. ninja는 요청한 대상에 이르는 동작의 입력만 확인하므로 쓰이지 않는 도구는 문제가 되지 않는다.
2. 경로로 부르는 소스 파일: 같은 Go 코드에서 `prebuilts/...` 같은 소스 경로 문자열을 모두 모아, 체크아웃에 없는 것을 골랐다. 이 빌드가 쓰는 것은 `prebuilts/misc/linux-x86/yasm/yasm` 하나다. cc는 `.asm` 소스를 yasm으로 어셈블하고(`build/soong/cc/builder.go`의 `yasmCmd`, `CommandDeps`), `libjpeg-turbo`가 x86_64에서 `.asm` SIMD 소스를 쓴다. 나머지(`prebuilts/clang-tools`의 ABI 도구, `prebuilts/abi-dumps`, `toolchain/pgo-profiles/orderfiles` 등)는 `SKIP_ABI_CHECKS`나 이 묶음이 쓰지 않는 기능에만 걸린다.
3. Soong이 이름으로 붙이는 의존(`AddHostToolDependencies`, `AddFarVariationDependencies` 등의 문자열): cc, Rust, Python, genrule, aconfig, aidl, hidl, sysprop에서 트리에 없는 이름은 변형 이름(`link`, `static`, `rlib`)뿐이었다.

플러그인이 닿는 모듈을 Android.bp에서 따라가(41개), 트리에 없는 것의 폴더를 골랐다. `external/rust/android-crates-io`의 `protobuf-codegen`, `protobuf-parse`, `tempfile`, `fastrand`, `rustix`, `errno`, `which`(17은 `getrandom`도)다.

고친 것: 잠금이 그 상자 폴더들과 `prebuilts/misc`(cone `linux-x86/yasm`, 커밋은 두 빌드의 매니페스트에서)를 받는다. 바꾼 잠금으로 세 번째 실행 뒤의 훑기와 위의 확인을 다시 돌려 걸리는 것이 없음을 보았다. `prebuilts/misc`의 루트 `Android.bp`는 라이선스와 `dirgroup` 하나뿐이다.

남은 것: 의존으로 붙는 모듈이 트리에 없으면 ninja가 아니라 그 동작이 실행될 때 "missing dependencies"로 실패한다. 그런 것은 다음 실행의 `m -k` 요약에 모두 나온다.

### 다섯 번째 실행(run 42412209469, 네 작업)과 빌드 전 입력 확인

네 작업 모두 ninja가 컴파일 전에 멈추었다.

```
ninja: 'external/boringssl/src/util/fipstools/inject_hash/inject_hash.go', needed by 'out/host/linux-x86/bin/go/bssl_inject_hash/linux_glibc_x86_64/pkg/bssl_inject_hash.a', missing and no known rule to make it
```

`bssl_inject_hash`는 boringssl의 FIPS 해시를 넣는 Go 도구(`blueprint_go_binary`)다. Go 모듈의 소스는 `ALLOW_MISSING_DEPENDENCIES`가 덮지 않는다. 앞의 정적 훑기는 AIDL, gensrcs, 라이선스, 경로로 부르는 도구를 보았지만 Go 모듈의 소스는 보지 않았다. 이렇게 훑기가 종류 하나를 놓칠 때마다, ninja가 첫 파일에서 멈추므로 실행 한 번에 파일 하나씩만 드러났다.

그래서 빌드 자체가 빠진 입력을 한꺼번에 보이게 했다. 두 빌드 스크립트(`framework/build.sh`, `translator/build.sh`)가 이제 세 단계로 돈다.

1. `m --skip-ninja <대상>`: Soong 분석만 하고 ninja 파일(`out/combined-<제품>.ninja`)을 만든다.
2. `check-ninja-inputs.py`(`.github/scripts/translator/`, 두 빌드가 함께 쓴다): `ninja -t graph <대상>`으로 대상에 이르는 그래프 전체를 받는다. 어떤 동작도 만들지 않는 파일(그래프의 잎)을 모두 골라, 그중 트리에 없는 것을 모두 적고 실패한다. 목록은 콘솔과 `out/missing-inputs.txt`(로그 artifact에 포함)에 남는다. `-t graph`는 모든 ninja 판에 있다.
3. 둘 다 통과하면 `m -k`로 진짜 빌드를 한다.

이 확인은 ninja가 멈추는 바로 그 조건(입력이 없고 만드는 규칙도 없음)을 대상의 그래프 전체에 대해 한 번에 본다. 그래서 다음 실행은 이런 파일을 종류와 상관없이 모두 한 목록으로 보인다. 의존 누락으로 처리된 모듈은 Soong이 오류 동작으로 바꾸므로 이 목록이 아니라 `m -k`의 요약에 나온다.

이번 오류도 고쳤다. 정적 훑기에 Go 모듈(`bootstrap_go_package`, `blueprint_go_binary`)의 `srcs`를 더해 보니, 트리에 없는 것은 boringssl의 셋(`bssl_inject_hash`, 그것이 쓰는 `bssl_ar`, `bssl_fipscommon`)이었다. boringssl의 cone에 `src/util/ar`, `src/util/fipstools/fipscommon`, `src/util/fipstools/inject_hash`를 더했다. `src/util`과 `src/util/fipstools` 바로 아래의 파일(Go 스크립트 등)은 조상 폴더라 함께 들어오고, 그 안에 Android.bp는 없다.

### 여섯 번째 실행(run 42413908578, 네 작업)과 고친 것

빌드 전 입력 확인은 네 작업 모두 통과했다(16은 약 9,700개, 17은 약 26,000개 입력, 빠진 것 0). 그 확인은 번역기 빌드(run 42413953470, 두 판)에서도 통과했다. 16의 두 작업은 처음으로 컴파일까지 갔다. 17의 두 작업은 ninja가 실행 중에 멈추었다.

```
ninja: 'frameworks/base/core/jni/android_media_MediaMetricsJNI.h', needed by '.../libandroid_text_flags_rust.rlib', missing and no known rule to make it
```

이 파일은 `media/jni`의 같은 이름을 가리키는 링크인데, cone이 `media/jni`를 받지 않았다. 입력 확인이 링크 자체가 있는지만 보아(`lexists`) 놓쳤다. 이제 링크를 따라가 대상이 있는지 본다(`exists`).

16의 컴파일 오류는 `error.log`에서 모았다(두 작업이 같다).

| 오류 | 개수(작업 하나) | 원인 |
|---|---|---|
| `'build/build_config.h' file not found` | 409 | pdfium의 `build` 폴더를 받지 않음 |
| `'build/XMP_BuildInfo.h' file not found` | 31 | XMP의 `build` 폴더를 받지 않음 |
| `'native_bridge_support/weak_for_native_bridge.h'` (`-include`) | 24 | arm-optimized-routines의 그 폴더를 받지 않음 |
| `src/__support/macros/config.h`, `hdr/types/*.h`, `include/llvm-libc-types/*.h` | 50여 | llvm-libc의 `src` 일부, `hdr`, `include`만 받음 |
| `utils/Errors.h`, `utils/FastStrcmp.h`, `utils/KeyedVector.h`, `utils/Log.h` | 20여 | Soong의 전역 include 폴더 `system/core/include`(`libutils/include`로 가는 링크)를 받지 않음 |
| `contrib/optimizations/insert_string.h` | 2 | zlib의 루트 파일만 받음 |
| `../include/cxx.h`, Rust `file not found for module syntax`와 그 뒤의 Rust 오류 | 50여 | cxx의 `include`, `syntax`, `gen/src`를 받지 않음(`gen/cmd/src/syntax` 등은 그 폴더로 가는 링크) |
| `missing dependencies: module source path "external/rust/crabbyavif/include" does not exist` | 1 | crabbyavif의 `include` |
| `missing dependencies: stats-log-api-gen` | 4 | SurfaceFlinger와 libhwui의 statslog 소스를 만드는 도구가 `frameworks/proto_logging`에 있는데 그 프로젝트가 없음 |

statslog 생성 헤더를 기다리는 SurfaceFlinger와 libhwui의 소스는 컴파일되지 않았다. 그래서 그 다음 층은 이 로그에 없다.

같은 종류를 한 번에 찾으려고 세 가지를 확인했다.

1. 링크: 고정한 커밋마다 트리의 링크(모드 120000)와 그 대상을 모두 받아(4,503개), 체크아웃 안의 링크 중 대상이 체크아웃 밖인 것을 골랐다. 빌드에 걸리는 것은 `system/core/include`와 `hardware/libhardware/include`(전역 include 폴더, 폴더째 받지 않음), `frameworks/av/include/media`의 셋(`libaudioprocessing`, `libeffects/factory`, `libmediaplayerservice`의 `include`로), `frameworks/base/core/jni`의 둘(`media/jni`로), cxx의 셋이다. 나머지는 Linux arm64와 macOS 도구, 시험 자료, 문서다.
2. include: 오류가 난 프로젝트들(pdfium, XMP, llvm-libc, zlib, cxx, arm-optimized-routines, crabbyavif)을 새 cone으로 실제로 받아(두 판 합쳐 약 330 MB, `.scratch`), 모든 C/C++ 파일의 `#include`가 같은 프로젝트의 파일을 가리키는데 그 파일이 체크아웃에 없는 경우를 찾았다. 남은 것은 pdfium의 시험(`testing/`)과 끈 XFA(`xfa/`, `fxbarcode/`)뿐이다.
3. 도구: `stats-log-api-gen`이 닿는 모듈을 따라가니(16은 285개, 17은 293개) `frameworks/proto_logging` 말고는 모두 트리에 있었다.

고친 것:

- 통째로 받는다(작은 프로젝트): zlib, cxx, arm-optimized-routines, crabbyavif, 그리고 새로 더하는 `frameworks/proto_logging`(커밋은 두 빌드의 매니페스트에서).
- cone에 더한다: pdfium `build`, `core`(전체), XMP `XMPCommon`, `XMPCore`, `XMPFiles`, `XMPFilesPlugins`, `build`, `third-party`(`docs`, `samples`, `tools`만 빼고), llvm-libc `hdr`, `include`, `libc`, `src`(전체), `system/core`의 `include`, `hardware/libhardware`의 `include`, `frameworks/av`의 세 `include` 폴더, `frameworks/base`의 `media/jni`.
- `frameworks/base/media/jni`의 Android.bp 넷은 `exclude`로 지운다. 받는 이유는 링크 대상 두 파일뿐이고, 그 모듈은 빌드가 쓰지 않는다.

바꾼 잠금으로 앞의 훑기(AIDL, gensrcs, 라이선스, Go 소스, 경로로 부르는 도구, 링크)를 다시 돌려 걸리는 것이 없음을 보았다. 남은 링크는 XMP의 macOS 플러그인 묶음(빌드하지 않음)과 위의 도구, 시험 자료뿐이다.

남은 것: SurfaceFlinger, libhwui, libEGL과 그 아래 라이브러리(frameworks/native, frameworks/base, Skia 등)의 소스는 이번에 받아 보지 않았다. 컴파일이 처음으로 그 소스까지 가므로 그 헤더는 다음 실행이 보인다. `m -k`라 서로 기다리지 않는 소스는 모두 시도되므로, 그 층의 빠진 헤더는 한 실행에 함께 나온다.

### 일곱 번째 실행(run 42417890599, 네 작업)과 고친 것

프레임워크 쪽이 네 작업 모두 컴파일되었다. 실패한 동작은 16이 작업마다 819개, 17이 65개였다. `error.log`의 `FAILED` 블록마다 첫 오류를 모아 원인으로 묶었다.

| 원인 | 16 | 17 |
|---|---|---|
| Skia `include/sksl/SkSLVersion.h`, `SkSLDebugTrace.h`(Skia, libhwui, RenderEngine) | 813 | 0 |
| `upb/port/def.inc`(protobuf의 upb) | 0 | 59 |
| `hardware_legacy/power.h`(PowerHalLoader) | 1 | 1 |
| Rust bindgen 동작마다 `Unable to find libclang` | 5 | 5 |

17에는 Skia 오류가 없었다. 17의 Skia도 같은 cone이고 같은 헤더를 읽으므로(아래 확인), 그 소스가 이번에 컴파일 단계까지 가지 않았던 것으로 보고 두 판 모두 고친다.

- bindgen: Soong은 bindgen을 C 컴파일러와 다른 Clang으로 돌린다(`build/soong/rust/bindgen.go`의 `bindgenClangVersion`, 16은 `clang-r563880`, 17은 `clang-r584948`). `LIBCLANG_PATH`가 그 판의 `lib/`인데, 잠금은 C 컴파일러의 Clang(`{clang}`)만 받았다. 그 판의 `bin`과 `lib`를 더 받는다(판마다 약 2 GB).
- `hardware_legacy/power.h`: Soong의 전역 include 폴더 `hardware/libhardware_legacy/include`의 파일인데 그 프로젝트가 잠금에 없었다. 파일 31개짜리 프로젝트라 통째로 받는다(커밋은 매니페스트에서).

같은 층을 한 번에 찾으려고, 이번에는 잠금의 소스 프로젝트를 모두 잠금의 cone 그대로 실제로 받았다(프리빌트, `build/`, Rust 상자, Go 프로젝트는 빼고 판마다 약 1.6 GB, `.scratch`). 그리고 세 라이브러리가 닿는 모듈(묶음의 모듈 목록과, 그 뒤 더한 호스트 도구 `stats-log-api-gen`, `aprotoc`, `aconfig`, `hidl-gen`, `aidl` 등에서 따라간 모듈)의 C, C++, 어셈블리 소스를 시작점으로 `#include`를 끝까지 따라갔다(16은 소스 5,201개에서 파일 12,769개, 17은 5,324개에서 13,105개). 찾는 곳은 소스의 폴더, 그 모듈들이 적은 include 폴더, Soong의 전역 include 폴더다. 체크아웃에 없고 고정한 커밋에는 있는 헤더가 다음이었다.

- Skia `include/sksl`, `include/third_party`(16, 17).
- protobuf `upb/port`, `rust/cpp_kernel`(17, protoc의 Rust 생성기가 쓴다).
- 그 밖에는 조건부로만 읽히는 것뿐이다. pdfium의 시험과 끈 XFA, googletest의 abseil flags(`GTEST_HAS_ABSL`), Skia의 Rust BMP와 Vello가 그렇다.

어느 프로젝트에도 없는 include 경로도 살폈다. 생성되는 헤더(AIDL, perfetto의 `pbzero`), 다른 플랫폼의 헤더, Clang 자신의 헤더(`sanitizer/*`)뿐이었다. 빠진 프로젝트는 `hardware/libhardware_legacy` 하나다.

고친 것: 위의 cone 넷과 Clang 두 폴더, 새 프로젝트 하나를 잠금에 더했다. 바꾼 잠금으로 받아 같은 확인을 다시 돌렸고, 남은 것은 조건부 헤더뿐이었다. 앞의 훑기(AIDL, gensrcs, 라이선스, Go 소스, 링크)도 깨끗했다.

남은 것: 이 확인은 `#if`를 보지 않으므로, 실제로는 읽히지 않는 헤더를 보고할 수는 있어도 읽히는 헤더를 놓치지는 않는다. 다만 생성되는 소스(AIDL, protobuf, 생성 헤더)의 include는 따라가지 못한다. 그리고 묶음의 모듈 목록이 정적 추정이라 거기 없는 모듈의 소스는 시작점이 아니다. 링크는 아직 한 번도 돌지 않았으므로 링크 오류(빠진 정적 라이브러리, 심볼)는 다음 실행이 처음 보인다.

### 남은 위험과 확인할 것

- 프로젝트 목록은 읽어서 만든 추정이다. 첫 실행의 `m -k` 요약이 빠진 프로젝트를 보이고, `update-lock.py --add`로 더한다. kati가 `bp4a`, `cp2a`와 이 제품을 받아들이는지, Soong만 쓰는 빌드에서 설치 경로를 대상으로 줄 수 있는지는 번역기 빌드와 같이 실행에서 확인한다.
- 패치는 받은 소스에 정확히 적용됨을 확인했지만 컴파일하지 않았다. 컴파일 오류는 첫 실행에서 고친다.
- 실제 복구는 PC에서 본다(NFR-5의 수동 확인). 앱 창 여러 개를 연 채 `dxcap -forcetdr`로 GPU를 리셋하고, 몇 초 안에 모든 창이 다시 그려지는지, system_server의 pid가 그대로인지, 스크롤 위치와 입력한 글자가 남는지 본다. 결과는 이 절에 적는다.
- 아무 프로세스도 GPU를 쓰지 않는 동안 리셋되면, 처음으로 그리는 프로세스가 손실을 만날 때까지 아무도 알지 못한다. 그 프로세스가 SurfaceFlinger면 모든 앱에 알린다. 앱이면 그 앱만 다시 그리고, SurfaceFlinger는 그 앱의 새 버퍼를 가져오다 손실을 만난다. 완전히 멈춘 화면에서 곧바로 다시 그리려면 호스트가 리셋을 게스트에 알려야 한다(예: 제어 채널의 알림을 받아 `debug.dsa.gpu.resets`를 바꾸는 시스템 쪽 처리). 제어 프로토콜과 정책을 바꾸는 일이라 소유자에게 따로 제안한다.
- WebView(Chromium)는 자기 GPU 스레드의 컨텍스트 손실을 스스로 처리한다. 그 동작은 확인하지 않았다.
- `SkiaVulkanPipeline`과 하드웨어 비트맵 업로더의 Vulkan 경로는 이 이미지들에서 쓰이지 않는다. 업로더의 Vulkan 경로는 `GrDirectContext`를 만들지 못하면 여전히 끝낸다.
- 보호 콘텐츠(protected) 컨텍스트는 다시 만들지만, 보호 버퍼의 다시 가져오기는 시험하지 않았다(DSA에 DRM 경로가 없다).

## R20. 내비게이션 막대 없는 창의 목록 아래 여백: 코드가 패딩을 정하는 곳과 다시 컴파일할 앱 (FR-22, FR-5)

### 확인한 자료
- Android 16 이미지 입력(빌드 15581820, BP4A.251205.006)의 `Settings.apk`, `DocumentsUI.apk`, `com.android.permission.capex` 안의 `PermissionController.apk`. Android 17(빌드 16373615)의 `Settings.apk`, `DocumentsUI.apk`. 모두 `.scratch/list-bottom-margin/`에 있다.
- AOSP 소스의 `TopLevelSettings.java`, `DirectoryFragment.java`, idmap2의 `ResourceMapping.cpp`, otatools의 `releasetools/apex_utils.py`와 `sign_target_files_apks.py`.
- Android 16 target_files의 `oat/` 목록과 각 odex의 oat 헤더. Release image 42329110634(2026-11-07)의 빌드 로그.

### 방법
- 레이아웃은 SDK build-tools 37.0.0의 `aapt2 dump xmltree`로 읽었다. dex는 `make-image.py`의 `dex_methods`와 `dex_instructions`로 메서드를 풀어 보았다. 고친 APK도 같은 방법으로 다시 읽어 결과를 확인했다.

### 찾은 것
- **Settings 홈(16)**: `TopLevelSettings.onCreateRecyclerView`가 `setPadding(mPaddingHorizontal, 0, mPaddingHorizontal, 0)`을 부른다. 16 빌드에는 `setPaddingHorizontal`이 없고(두 창 패딩 코드가 컴파일에서 빠졌다) `mPaddingHorizontal`에 쓰는 곳이 dex 어디에도 없다. 목록 스타일 `PreferenceFragmentList.Material`은 좌우를 0으로 둔다. 그래서 이 호출이 바꾸는 것은 레이아웃(오버레이가 24 dp를 준다)의 아래 패딩뿐이다.
- **Settings 홈(17)**: `setPaddingHorizontal`이 `isRunningInFreeformWindow`(캡션 막대 인셋이 보이는지)일 때만 `dashboard_padding_bottom`(16 dp)을 아래에 준다. DSA 창의 캡션은 호스트가 게스트 밖에 그리므로 게스트에는 캡션 막대 인셋이 없고, 아래 패딩은 0이다. 이 dimen을 읽는 것은 17 Settings 전체에서 이 메서드 하나다(dex와 컴파일된 XML 모두 확인).
- **모든 앱 목록**: `manage_applications_apps.xml`의 RecyclerView에는 패딩이 없고 코드도 패딩을 정하지 않는다. 16과 17 모두 같다. 같은 레이아웃의 다른 요소가 `paddingBottom`을 써서 이름이 이미 파일에 있다.
- **PermissionController**: 목록은 androidx의 `preference_recyclerview`(`paddingBottom` 0dp)다. 앱이 `<overlayable>`을 선언하므로 idmap2는 목록에 없는 리소스의 오버레이를 거부한다(`ResourceMapping.cpp`의 `CheckOverlayable`). 앱은 permission APEX 안에 있다. `sign_target_files_apks`는 이 APEX를 서명할 때 이미 페이로드를 `deapexer`로 풀고, 안의 APK를 서명하고, `apexer --payload_only`로 다시 싸고, 압축 APEX면 `apex_compression_tool`로 다시 압축한다(`apex_utils.ApexApkSigner`). 같은 도구가 otatools에 있다.
- **파일(16)**: `DirectoryFragment.updateLayout`이 목록 아래를 `getSaveLayoutHeight()`(Material 3면 `bottom_container`, 아니면 `container_save`의 높이)로 채우고, 그 막대가 없으면 0이다. 17은 목록 모드에서 `list_container_padding_bottom`(48 dp)을 쓰고 이 메서드가 없다. 16 DocumentsUI에는 24 dp 리소스로 쓸 만한 필드 참조가 없지만, `getResources`, `getDisplayMetrics`, `DisplayMetrics.density`의 참조는 있다.
- **dexopt**: 16 target_files에서 앱의 odex가 자기 파티션에 있는 것은 KeyChain, WallpaperBackup, FusedLocation, InputDevices, SettingsProvider, Telecom(모두 `speed`, 사유 `prebuilt`)과 CuttlefishService(`verify`, DSA가 지운다)다. Settings와 DocumentsUI를 포함한 나머지는 `SYSTEM_OTHER`에만 있고(`verify`) DSA 디스크에는 실리지 않는다. 서명은 APK의 dex를 바꾸지 않으므로(엔트리의 CRC가 같다) 앞의 앱들의 vdex는 서명 뒤에도 맞는다. Settings와 DocumentsUI는 2026-11-07의 릴리스 빌드에서 `speed`로 컴파일되었다(로그의 `compiled SYSTEM_EXT/priv-app/Settings/Settings.apk with speed: 52430 KiB`, 4개 이미지 모두). APEX 안의 PermissionController는 공개 빌드도 dexpreopt하지 않는다.

### 결정
- Settings 16 홈은 그 `setPadding` 호출을 건너뛴다. Settings 17 홈은 `isRunningInFreeformWindow`가 참을 돌려주고, Settings 오버레이가 `dashboard_padding_bottom`을 24 dp로 바꾼다(그 dimen을 읽는 Settings에만 넣는다. 16에 넣으면 idmap2가 부팅마다 경고한다).
- 모든 앱 목록과 PermissionController는 APK 안의 컴파일된 레이아웃에 `paddingBottom` 24 dp를 넣거나 바꾼다. dex를 고칠 일이 아니다: 패딩이 레이아웃의 것이고 코드가 덮어쓰지 않는다. permission APEX는 서명 전에 서명과 같은 방법으로 풀고 다시 싸며, 서명 뒤에 다시 풀어 편집이 남았는지 확인한다.
- 파일 16은 `getSaveLayoutHeight`를 같은 크기의 코드로 바꿔 막대 높이와 24 dp(밀도로 환산, `getDimensionPixelSize`와 같은 반올림) 중 큰 값을 돌려준다.
- 공개 빌드의 odex 목록을 이미지의 target_files에 `META/dsa_prebuilt_oat.json`으로 남기고, dex가 바뀐 앱은 같은 필터, 같은 공유 라이브러리, 같은 부트 이미지로 다시 컴파일한다. `check-image.py`가 이 목록으로 이미지를 확인한다.

### 확인하지 못한 것
- 소유자 PC에서 Settings의 `oat/`가 없었다는 관찰은 위 릴리스 로그와 맞지 않는다. 설치된 이미지의 버전과, 실제 위치(`/system_ext/priv-app/Settings/oat/x86_64/`)를 PC에서 확인해야 한다.
- 고친 메서드를 ART가 받아들이는지는 이 PC에서 돌려 보지 않았다. CI의 이미지 빌드에서 dex2oat가 Settings와 DocumentsUI를 `--abort-on-hard-verifier-error`로 컴파일하므로, 검증기가 거부하는 메서드가 있으면 빌드가 멈춘다. 화면의 여백은 실제 PC에서 확인한다.

## R21. USB로 연결한 안드로이드 폰에서 게스트를 돌리고, 그리기와 창은 PC가 맡을 수 있는가 (두 번째 VM 백엔드)

**기준.** 2026-11-08. 기기에서 실행해 보지 않았다. 아래 항목은 **[소스]**(코드나 정책 파일을 직접 읽어 확인), **[문서]**(공식 문서), **[보도]**(언론과 커뮤니티 보고), **[추론]**(읽은 것에서 이끌어 낸 것) 중 하나로 표시한다.

### 질문

Windows의 Hyper-V VM 대신 USB로 연결한 폰의 AVF(Android Virtualization Framework) VM에서 DSA 게스트 이미지(arm64)를 돌린다. 폰은 CPU, 메모리, ART, 앱만 맡는다. gfxstream 스트림과 제어 채널은 USB로 PC에 가고, PC의 GPU가 그리며, PC가 지금처럼 태스크마다 창 하나를 띄운다. 폰 자신의 앱은 관여하지 않고, 폰은 잠긴 채 화면이 꺼져 있다.

### 확인한 자료

- AOSP `platform/packages/modules/Virtualization`의 `android17-release`(22f1c9e, 2026-04-24)와 공개 `main` 미러(175a51b, 2025-03-26). 읽은 곳: `android/android.system.virtualmachine.res/AndroidManifest.xml`, `android/virtmgr/src/virtualmachine.rs`와 `crosvm.rs`, `android/virtualizationservice/src/aidl.rs`와 AIDL(`VirtualMachineRawConfig`, `GpuConfig`, `IVirtualMachine`), `android/vm/src/`, `libs/vmconfig`, `libs/libavf`, `android/TerminalApp`, `build/debian/vm_config.json`, `build/microdroid/`, `guest/pvmfw/`, `docs/custom_vm.md`와 `getting_started.md`, `tests/`의 `@VsrTest`.
- AOSP `platform/system/sepolicy` `android17-release`(e066568, 2026-04-20)와 `android16-release`: `private/shell.te`, `crosvm.te`, `virtualizationmanager.te`, `vmlauncher_app.te`, `untrusted_app_all.te`, `te_macros`, `seapp_contexts`.
- `frameworks/base` `android16-release`(99b01a6): `PermissionManagerServiceImpl.java`, `PowerManagerService.java`, `packages/Shell/AndroidManifest.xml`.
- `packages/modules/adb` `android16-release`와 `android17-release`(9084198): `transport.cpp`, `sockets.cpp`, `adb.h`.
- 커널 `kernel/common` `android14-6.1`의 `f_accessory.c`, `android15-6.6`의 `android_f_accessory.c`.
- DSA가 쓰는 gfxstream(d047a572)의 `host/RenderControl.cpp`, `host/virtio-gpu-gfxstream-renderer.cpp`, `guest/renderControl_enc/`. DSA의 `dsa/graphics/patches/0001`, `0003`, `0008`과 `dsa/guest/*/src/host_link.cpp`.
- 보도와 글: Android Authority의 VSR 의무화, Snapdragon, Galaxy S26, One UI 8.5 기사, lyc8503의 Snapdragon Gunyah 글, besworks의 Pixel 사용자 빌드 `vm run` 글, Qualcomm 지원 포럼, XDA의 adb 속도 글, scrcpy PR #646. 출처는 절 끝에 모았다.

### 1. 어느 폰이 사용자 정의 커널과 디스크를 쓰는 비보호(non-protected) VM을 돌리는가

- **VSR은 AVF 자체만 요구하고, 비보호 VM은 요구하지 않는다.** [소스] `MicrodroidCapabilitiesTest.avfIsRequired`(`VSR-7.1-001.004`)는 vendor API 레벨이 202404(Android 15로 출시한 칩셋) 이상이면 `FEATURE_VIRTUALIZATION_FRAMEWORK`를 요구한다. 시계, 자동차, TV는 빠진다. 같은 파일의 다른 시험은 "보호 VM과 비보호 VM 중 적어도 하나"만 요구한다. 그래서 보호 VM만 되는 칩도 VSR을 만족한다. [보도] Android Authority가 같은 내용을 보도했고(대상 칩: Snapdragon 8 Elite, Dimensity 9400, Exynos 2500), Google 직원이 "Android 16부터 AVF가 필수"라고 말했다는 보도도 있다.
- **지원 여부는 `ro.boot.hypervisor.vm.supported`(비보호)와 `ro.boot.hypervisor.protected_vm.supported`(보호)가 정한다.** [소스] `vm info`가 `hypervisor_props`로 이 둘을 읽는다. 비보호가 거짓이면 Terminal 앱은 "Non-protected VMs are not supported on this device"로 실패한다.
- **Google Pixel.** [문서] AVF 문서는 Pixel 6, 6 Pro, 7, 7 Pro, Fold, Tablet을 대상으로 적는다. Pixel 6과 6 Pro에는 AVF가 들어 있지만 기본으로 꺼져 있고, 켜려면 Android 14 이상에서 `fastboot flashing unlock`과 `fastboot oem pkvm enable`이 필요하다(부트로더 잠금 해제, 데이터 초기화). [보도] Terminal 앱은 Android 15 QPR2부터 Pixel에 들어갔고, Pixel 10은 Android 16 QPR2에서 Terminal의 GPU 가속(gfxstream)까지 켠다. Pixel 7 이후(Tensor G2 이후)는 잠금 해제 없이 비보호 VM이 된다고 본다([보도]와 [추론], 기기로 확인하지 않음).
- **Samsung.** [보도] 비보호 VM이 되는 것은 Exynos와 MediaTek 기기뿐이다. Galaxy Z Flip7(Exynos 2500)이 Pixel 아닌 첫 Terminal 지원 폰이었고, Galaxy S26과 S26+(Exynos 2600), A56(Exynos 1580), Tab S11(Dimensity 9400+)이 된다. Snapdragon인 S25 시리즈, S26 Ultra, Z Fold7은 안 된다. One UI 8.5는 Terminal에 그래픽 앱과 저장소 접근을 더했다. Knox 때문이라는 추측은 확인되지 않았다.
- **Qualcomm.** [보도] Snapdragon은 pKVM이 아니라 Qualcomm의 Gunyah 하이퍼바이저를 쓰고, 출시된 모든 Snapdragon(8 Elite Gen 5까지)이 보호 VM만 지원한다. 비보호 VM을 열어 달라는 요청이 Qualcomm 포럼에 있지만 답이 없다. [소스] crosvm에는 Gunyah 백엔드가 있다. 보호 VM으로 우회하는 길은 아래 3에 적는다.
- **MediaTek.** [보도] Dimensity 9400, 9400+ 이후가 비보호 VM을 지원한다. Xiaomi 15T Pro(MediaTek)는 Terminal이 돌고, 같은 회사의 Snapdragon인 Xiaomi 17 Pro는 실행하면 죽는다. 그 밖의 OEM(OPPO, vivo, OnePlus의 Dimensity 기기)은 확인하지 못했다.

### 2. 누가 VM을 만들 수 있는가, 어떤 제한이 있는가

- **권한.** [소스] `MANAGE_VIRTUAL_MACHINE`은 `signature|preinstalled|development`, `USE_CUSTOM_VIRTUAL_MACHINE`은 `signature|development`, `DEBUG_VIRTUAL_MACHINE`은 `signature`다. `virtmgr`는 raw 설정(Microdroid가 아닌 모든 VM)을 "custom"으로 보고 `USE_CUSTOM_VIRTUAL_MACHINE`을 확인한다(`is_custom_config`).
- **shell(adb)은 두 권한을 가진다.** [소스] `packages/Shell/AndroidManifest.xml`이 `MANAGE_VIRTUAL_MACHINE`, `USE_CUSTOM_VIRTUAL_MACHINE`, `DEBUG_VIRTUAL_MACHINE`, `WAKE_LOCK`, `DEVICE_POWER`, `INTERNET`을 요청한다. `shell.te`의 `virtualizationservice_use(shell)`은 `userdebug_or_eng`로 감싸여 있지 않으므로 사용자 빌드에도 있다.
- **사용자 빌드에서 root 없이 `vm run`이 된다(소스로는 그렇고, 기기 보고 하나가 맞는다).** [소스] `vm` 도구는 JSON의 커널, initrd, 디스크를 스스로 열어 fd로 넘긴다(`vmconfig::to_parcelable`의 `open_parcel_file`). crosvm은 `shell_data_file`을 `open`할 수는 없지만(사용자 빌드), 넘겨받은 fd로 읽고 쓰는 것은 허용된다(`crosvm.te`의 `{ getattr read ioctl lock }`와 `shell_data_file:file write`). 그래서 `/data/local/tmp`의 파일로 VM을 띄울 수 있다. [문서] `custom_vm.md`는 "rooted AVF-enabled device"와 `adb root`를 예로 들지만, 이는 예시 절차이고 코드가 root를 요구하지는 않는다. [보도] besworks는 Android 15 Pixel 사용자 빌드에서 root 없이 `adb shell /apex/com.android.virt/bin/vm run`으로 Arch VM을 부팅했고, 네트워크(TAP)만 되지 않았다고 적었다.
- **일반 앱도 개발 권한을 받으면 만들 수 있다.** [소스] 두 권한은 `development` 보호 수준이고, `PermissionManagerServiceImpl`은 개발 권한을 `pm grant`로 주는 것을 허용한다(testOnly 확인은 그 경로에 없다). `untrusted_app_all.te`도 `virtualizationservice_use`를 가진다. 다만 Java API(`android.system.virtualmachine`)는 `@SystemApi`이고, 사용자 정의 이미지 설정(`VirtualMachineCustomImageConfig`)은 숨은 API다. 일반 앱이 쓰려면 숨은 API 제한을 넘거나, 클라이언트가 `virtmgr`를 직접 실행하는 방식(`te_macros`의 `domain_auto_trans($1, virtualizationmanager_exec, ...)`)으로 안정되지 않은 AIDL을 직접 말해야 한다. 안정된 C API인 `libavf`(`AVirtualMachine_createRaw`, `AVirtualMachine_connectVsock`)는 LLNDK라 벤더 프로세스용이다.
- **Linux Terminal 앱.** [소스] `com.android.virtualization.terminal`은 platform 서명 priv-app이고 SELinux 도메인이 `vmlauncher_app`이다. 이 도메인만 `vsock_socket`을 직접 만들고 `listen`, `accept`할 수 있다(`RELEASE_AVF_ENABLE_NETWORK` 플래그일 때). Terminal은 `specialUse` 포그라운드 서비스로 VM을 유지한다.
- **vsock 방향 제한이 설계를 바꾼다.** [소스] `te_macros`는 클라이언트에게 `virtmgr`가 만든 vsock fd의 `read`, `write`만 주고 "we do not grant permission to create a vsock"라고 적는다. 즉 shell이나 일반 앱은 호스트 쪽(CID 2)에서 vsock을 `listen`할 수 없고, `IVirtualMachine.connectVsock(port)`로 **폰 쪽에서 게스트로** 연결만 할 수 있다. 지금 DSA 게스트의 모든 연결(gfxstream의 `HvSocketStream`, hwcomposer, 오디오, 카메라, 센서, codec2, channeld)은 게스트가 `VMADDR_CID_HOST`로 거는 방향이므로 그대로는 받을 쪽이 없다.
- **메모리.** [소스] `memoryMib`의 기본은 256 MiB이고 상한 확인은 `virtmgr`에 없다. 실제 상한은 폰의 여유 메모리다. Terminal은 4096 MiB를 쓴다. 메모리 반환은 `balloon`을 요청하고 기기가 `hypervisor.memory_reclaim.supported`를 참으로 둘 때만 `--balloon-page-reporting`으로 켜진다. DSA가 Hyper-V에서 쓰는 빈 페이지 보고와 같은 방식이지만, 기기마다 켜졌는지 확인해야 한다.
- **CPU.** [소스] `CpuCount(n)`이나 `MatchHost`(`--host-cpu-topology`, arm64는 `--virt-cpufreq`)를 고른다. `vm` 도구의 기본은 vCPU 1개다.
- **장치.** [소스] 디스크(raw 이미지나 파티션으로 만든 composite 디스크, virtio-blk), 공유 경로(virtio-fs, vhost-user), 콘솔, 입력, 오디오(vhost-user snd), USB 패스스루(`UsbConfig`), 네트워크(TAP, `createTapInterface`가 `INTERNET`과 `USE_CUSTOM_VIRTUAL_MACHINE`을 확인), GPU와 디스플레이(`GpuConfig`, `DisplayConfig`)가 있다. GPU와 디스플레이는 `paravirtualized_devices` 빌드 플래그가 없으면 경고만 내고 무시된다. Terminal의 gfxstream 백엔드(`gfxstream-vulkan`, `gfxstream-composer`)는 **폰의 GPU**로 그리는 것이라 이 질문의 목적에는 쓰지 않는다. DSA는 이미 virtio-gpu 없이 스트림만으로 gfxstream을 돌린다(패치 0008, 0003).

### 3. DSA 안드로이드 게스트가 AVF VM에서 부팅할 수 있는가

- **안드로이드 계열 게스트가 AVF에서 도는 것은 이미 있다.** [소스] Microdroid는 "a (very) lightweight version of Android"(같은 소스, init, apexd, binder 사용)이고 AVF의 기본 게스트다. [보도] Google은 Pixel에서 ChromeOS(Ferrochrome)를 AVF로 시연했고, crosvm은 ChromeOS의 ARCVM(전체 안드로이드)과 Cuttlefish의 VMM이다. 전체 AOSP 시스템 이미지를 폰의 AVF로 부팅한 공개 사례는 찾지 못했다.
- **DSA 이미지를 그대로 쓸 수는 없다.** [추론] 지금의 ARM64 이미지(R10)는 Hyper-V용이다. 커널은 ACPI, VMBus, `hv_sock`, Hyper-V SCSI, PL011을 쓴다. AVF의 crosvm은 장치 트리, virtio-pci, virtio-blk, virtio-vsock, 8250 UART(`console=ttyS0`), GICv3, arch timer를 준다. binder 내장, memfd, cgroup 패치는 아키텍처나 하이퍼바이저와 무관하므로 그대로 쓴다(R10의 표). 디스크는 SCSI 순서가 아니라 composite 디스크의 파티션 GUID와 라벨로 찾을 수 있다(`vm_config.json`의 `partitions[].guid`, R11과 같은 방식). `androidboot.boot_devices`도 PCI 경로로 바뀐다(Microdroid의 `bootconfig.arm64`가 `2e000000.pci`를 쓴다).
- **보호 VM으로는 사용자 커널을 띄울 수 없다(Snapdragon의 유일한 길).** [소스] pvmfw는 게스트 커널을 AVB 해시 푸터로 검증하고, 신뢰하는 키는 빌드에 박힌 `pvmfw_embedded_key_pub.bin`과 설정의 추가 키뿐이다. 설정의 `customPvmfw`는 raw 설정에서 받지만 이것이 pKVM이나 Gunyah에서 실제로 보호 VM의 펌웨어를 바꾸는지는 확인하지 못했다. [보도] lyc8503은 OnePlus 13(8 Elite)에서 root로 crosvm을 직접 `--protected-vm-without-firmware`로 실행해 Debian과 Windows를 띄웠다. 1 GiB가 넘는 메모리는 자주 "Out of memory"로 실패해 hugepage 예약 모듈이 필요했고, virtio는 `CONFIG_DMA_RESTRICTED_POOL`(모든 I/O가 bounce 버퍼를 지난다)을 켜야 했다. 보호 VM의 메모리는 호스트에 빌려 준 것이라 유휴 메모리를 호스트가 돌려받는다는 DSA의 제약(INTENT §2)과도 맞지 않는다. 그래서 Snapdragon은 root 없이도, 제약 안에서도 대상이 아니다.

### 4. 화면을 끄고 잠근 채 계속 도는가

- **기기가 잠들면 VM도 멈춘다.** [소스] Android 17의 Terminal(`VmService.kt`)은 앱이 백그라운드로 가면 사용자가 고른 시간 동안 `PARTIAL_WAKE_LOCK`("TerminalApp:KeepAwake")을 잡는다. Google이 이 설정을 따로 둔 것은 웨이크 락 없이 화면이 꺼지면 커널 suspend로 vCPU가 멈춘다는 뜻이다([추론]).
- **shell UID의 웨이크 락은 Doze가 끄지 않는다.** [소스] `PowerManagerService.setWakeLockDisabledStateLocked`는 앱 UID(`>= FIRST_APPLICATION_UID`)의 부분 웨이크 락만 Doze, 캐시 상태, 저전력 대기에서 끈다. shell(2000)은 해당되지 않는다. 앱이라도 포그라운드 서비스 상태(`PROCESS_STATE_BOUND_FOREGROUND_SERVICE` 이하)면 Doze 중에도 꺼지지 않는다. shell은 `WAKE_LOCK`과 `DEVICE_POWER`를 가진다. 플랫폼 정책은 `/sys/power/wake_lock` 쓰기를 `system_suspend`와 `init`에만 주므로 `PowerManager`를 거쳐야 한다.
- **충전 중에는 깊은 Doze에 들어가지 않는다.** [문서] Doze는 기기가 전원에 연결되지 않았을 때만 시작한다. USB로 PC에 꽂혀 있으면 충전 상태이므로 Doze의 네트워크, 알람 제한은 사실상 걸리지 않는다. 다만 PC 포트가 충전 전류를 충분히 주지 못하면 배터리가 줄 수 있다([추론]).
- **앱 대기 버킷, 캐시 프리저, 팬텀 프로세스 정리.** [추론] 셋 다 앱 프로세스 대상이다. adb에서 `setsid`로 띄운 shell 프로세스와 그 자식(`virtmgr`, crosvm)은 해당되지 않는다. 일반 앱으로 띄우면 `virtmgr`와 crosvm이 그 앱의 자식이므로, 포그라운드 서비스가 아니면 팬텀 프로세스 정리와 캐시 프리저의 대상이 될 수 있다. 기기에서 확인하지 않았다.
- **VM의 수명은 클라이언트 프로세스에 묶인다.** [소스] 클라이언트가 `virtmgr`를 실행하고, 클라이언트는 그 프로세스 그룹을 죽일 수 있다(`te_macros`의 `sigkill`). [추론] 그러므로 VM을 띄운 프로세스가 USB 분리, adb 재시작에도 살아 있어야 한다. `adb shell`의 세션 종료는 SIGHUP을 보내므로 `setsid`로 떼어 낸 상주 프로세스가 필요하다.
- **메모리 압박.** [추론] 비보호 VM의 메모리는 crosvm의 익명 메모리이므로 폰 커널이 zram으로 내보낼 수 있고, lmkd가 고르는 대상은 프로세스의 `oom_score_adj`에 달렸다. shell에서 띄운 프로세스의 값과 lmkd가 이를 죽이는지는 확인하지 못했다.
- **발열.** [보도] lyc8503의 시험에서 8 Elite는 VM 안의 커널 컴파일로 SoC가 105°C에 이르러 중단했다. 충전 중 지속 부하는 폰의 열 관리가 CPU 클럭을 낮추게 하므로, 지속 성능은 처음 몇 분의 성능보다 낮다고 보아야 한다. 화면이 꺼져 있는 것은 열 예산에 유리하다([추론]).
- **잠금과 저장소.** [추론] 이미지를 `/data/local/tmp`(기기 암호화 영역)에 두면 재부팅 뒤 처음 잠금을 풀기 전에도 읽을 수 있다. 앱의 자격 증명 암호화 영역에 두면 첫 잠금 해제 전에는 VM을 띄울 수 없다. USB 디버깅이 켜져 있고 PC 키가 승인되어 있어야 한다. 기기에 따라 adb 승인이 7일 뒤 만료되는 설정이 있다.

### 5. 전송 경로와 비용

경로는 게스트(vsock) → 폰의 중계 프로세스 → USB → PC의 DSA 호스트다. USB 구간의 후보는 셋이다.

- **adb forward.** [소스] adb 패킷의 최대 페이로드는 1 MiB(`MAX_PAYLOAD`)다. 흐름 제어가 중요하다. 수신 쪽 확인을 미루는 `delayed_ack` 기능이 없으면, 로컬 소켓은 `WRTE` 하나를 보낸 뒤 `OKAY`가 올 때까지 읽기를 멈춘다(`sockets.cpp`의 "acks not deferred, blocking"). 그동안 쌓인 바이트는 다음 패킷에 합쳐지지만, 소켓마다 한 번에 패킷 하나만 날아가므로 어떤 메시지든 앞 패킷의 왕복을 기다릴 수 있다. adbd는 `delayed_ack`를 늘 알리지만, PC 쪽 adb는 환경 변수 `ADB_BURST_MODE=1`일 때만 켠다(`android17-release`에서도 같다). 켜면 소켓마다 32 MiB(`INITIAL_DELAYED_ACK_BYTES`)까지 확인 없이 보낸다. DSA가 adb를 쓴다면 자기 adb 서버를 이 변수로 띄우거나, ADB 프로토콜을 직접 말해야 한다. [보도] 처리량: USB 3 케이블에서 adb push와 pull이 146~202 MB/s(Xiaomi 13 Ultra, Xperia 5 II), USB 2에서 약 39.5 MB/s다. USB 2 bulk의 실효 상한은 약 38 MB/s다.
- **AOA(USB 액세서리 모드).** [소스] 커널의 액세서리 기능은 16 KiB 버퍼, 송신 요청 4개, 수신 요청 2개를 쓰고 SuperSpeed 서술자를 가진다(`android14-6.1`의 `f_accessory.c`, `android15-6.6`의 `android_f_accessory.c`). 앱이 `UsbManager.openAccessory`로 열 수 있어 adb와 개발자 옵션 없이 쓸 수 있다. 측정된 처리량은 찾지 못했다. 다만 VM 생성 자체에 `pm grant`(adb)나 shell이 필요하므로 adb를 완전히 없애지는 못한다.
- **USB 테더링(NCM).** [문서와 보도] Pixel은 NCM을 쓰고 USB 3에서 링크 속도가 수 Gbps다. 측정된 처리량과 지연은 찾지 못했다. 사용자가 테더링을 켜야 하고 PC의 네트워크 구성을 바꾸므로 기본 경로로는 맞지 않는다고 본다([추론]).

**왕복 시간 추정 [추론, 측정하지 않음].** USB 2 고속 bulk는 125 µs 마이크로프레임으로 일정을 잡고, USB 3은 그보다 짧다. 하지만 adb 경로는 게스트 vsock → 중계 프로세스 → adbd(FunctionFS) → USB → PC의 adb 서버 → TCP 루프백 → DSA로 사용자 공간을 여러 번 지나고, 화면이 꺼진 폰의 CPU는 깊은 유휴 상태에서 깨어나야 한다. 작은 메시지의 왕복을 USB 3에서 0.3~1 ms, USB 2에서 0.5~2 ms로 추정한다. 같은 PC 안의 hvsocket 왕복은 재지 않았지만 수십 µs 수준으로 본다. DSA가 잰 호스트 왕복 `wm.frame`(게스트에서 호스트로 가서 호스트 일을 하고 돌아오는 것)은 중앙 0.8 ms였다(위 "터치 지연의 구간별 실측"). USB 경로는 동기 호출마다 대략 0.3~2 ms를 더한다.

**gfxstream이 왕복을 줄이는 수단 [소스].** 호스트 기본값으로 `vkQueueSubmitAsyncGOOGLE`(비동기 제출), `VulkanQueueSubmitWithCommands`(명령 버퍼 기록을 제출 때 몰아 보냄), `VulkanBatchedDescriptorSetUpdate`(디스크립터 갱신을 제출 때까지 미룸)가 켜진다. `vkBeginCommandBufferAsyncGOOGLE`, `vkEndCommandBufferAsyncGOOGLE`, `vkResetCommandBufferAsyncGOOGLE`, `vkQueueWaitIdleAsyncGOOGLE`, `vkQueueSignalReleaseImageANDROIDAsyncGOOGLE`가 비동기다. `VulkanAsyncQsri`는 `GlAsyncSwap`이나 (`VirtioGpuNativeSync`와 `VirtioGpuFenceContexts`)가 켜질 때만 켜진다. DSA는 `VirtioGpuNext`만 끈다. 남는 동기 호출은 핸들이나 결과를 돌려받는 것들이다: `vkCreate*`, `vkAllocate*`, 펜스 대기와 상태, 메모리 요구 사항 질의, renderControl의 색 버퍼 생성.

**프레임 시간 영향 추정 [추론].**

| 경우 | 계산 | USB 3 | USB 2 |
| --- | --- | --- | --- |
| 정상 상태 UI 프레임 | 동기 호출 1~3개 × 왕복 + 제출당 8~25 KB(DSA 실측) | 약 0.5~3 ms 추가 | 약 1~7 ms 추가 |
| 앱 시작, 창 크기 변경 | 파이프라인, 이미지, 메모리, 색 버퍼 생성이 수백~수천 번 동기 호출 | 수백 ms~1 s 넘게 추가 | 그 두 배 |
| 큰 비트맵 하나(1080×2400 RGBA, 10.4 MB) | 처리량 | 약 50~70 ms | 약 270 ms |
| 게스트 안 동영상 디코드(1080p60 NV12, 약 187 MB/s) | 처리량 | adb 상한 근처 | 불가능 |

- 정상 상태 UI는 16.7 ms 예산 안에 들어가지만, 지금도 hwcomposer compose의 p90이 13 ms이므로 놓치는 프레임이 늘어난다.
- 가장 큰 비용은 앱 시작과 크기 변경 때의 동기 호출 수다. 실제 수는 DSA 추적으로 셀 수 있지만 아직 세지 않았다.
- 동영상은 DSA가 이미 codec2를 호스트로 보내므로(`dsa/guest/codec2/src/host_link.cpp`) 압축된 스트림(수 MB/s)만 지나야 한다. 카메라는 PC 카메라의 프레임을 게스트로 넣는 방향이라, 압축하지 않으면 USB 2로는 1080p30(약 93 MB/s)이 지나지 못한다.
- 패치 0003의 host-visible 메모리 복사는 바뀐 4 KiB 블록만 보내므로 지금 전송량은 작다. 다만 게스트가 GPU 결과를 다시 읽는 경우(쿼리 결과, 읽기용 버퍼, 스크린샷)에는 그 데이터가 USB로 돌아온다.
- 터치 입력은 PC에서 폰으로 한 방향이고 응답을 기다리지 않으므로 지연이 대략 USB 편도만큼 는다.

### 6. 판단

**root 없이 가능하다. 다만 개발자 옵션과 USB 디버깅이 필요하고, 비보호 VM을 지원하는 기기에서만 된다.** 근거: shell이 권한, SELinux, fd 전달 모두에서 사용자 정의 VM을 만들 수 있고([소스]), 같은 일이 사용자 빌드 Pixel에서 보고되었다([보도]).

- **대상 기기**: Pixel 7 이후(Pixel 6, 6 Pro는 부트로더 잠금 해제와 `fastboot oem pkvm enable`이 필요), Exynos 2500, 2600, 1580 Galaxy(Z Flip7, S26, S26+, A56), Dimensity 9400+ 이후 기기(Galaxy Tab S11, Xiaomi 15T Pro). **대상이 아닌 기기**: 모든 Snapdragon 기기(Galaxy의 Snapdragon 모델 포함)와 AVF 이전 칩셋.
- **주요 위험**:
  1. 앱 시작과 크기 변경의 동기 호출 왕복. 측정 전에는 사용성을 장담할 수 없다.
  2. 기기 범위가 좁고 OEM이 정한다. Snapdragon이 비보호 VM을 열지는 Qualcomm에 달렸다.
  3. AVF의 클라이언트 AIDL은 안정 API가 아니고 APEX 업데이트로 바뀐다. 안정 C API(`libavf`)는 벤더 전용이다.
  4. 폰 쪽에서 vsock을 `listen`할 수 없으므로 게스트의 모든 연결 방향을 바꾸는 중개가 필요하다.
  5. 장시간 지속 부하의 발열과 클럭 저하, USB 포트 전류 부족.
  6. 메모리 반환은 기기의 `hypervisor.memory_reclaim.supported`에 달렸다.
  7. 설치 크기: 시스템, 벤더, 데이터 디스크를 폰 저장소에 올려야 한다(수 GB).
  8. CI에 폰이 없으므로 검증은 소유자의 기기와 수동 점검에 의존한다.
- **두 번째 백엔드에 필요한 구성 요소**:
  1. **게스트 커널 구성**: crosvm arm64용(장치 트리, virtio-pci, virtio-blk, virtio-vsock과 `CONFIG_VSOCKETS_LOOPBACK`, 페이지 보고 balloon, 8250 콘솔, PSCI). binder 내장과 기존 패치는 유지하고 Hyper-V 장치는 뺀다.
  2. **게스트 이미지 변형**: virtio-blk와 파티션 GUID로 찾는 fstab과 `androidboot.boot_devices`, 메모리와 CPU 기본값, AVF의 `vm_config` 형식에 맞춘 composite 디스크 구성.
  3. **게스트 쪽 연결 중개**: 게스트 구성 요소가 `VMADDR_CID_HOST` 대신 게스트 안의 중개자(`VMADDR_CID_LOCAL`이나 유닉스 소켓)에 연결한다. 중개자는 폰이 걸어 온 vsock 연결 하나 위에서 다중화하거나, 제어 연결로 새 연결을 요청한다. gfxstream의 `HvSocketStream`과 각 `host_link`는 주소만 바꾸면 된다.
  4. **폰 쪽 실행기와 중계 프로세스**: adb로 올려 `setsid`로 상주하는 shell 프로세스(네이티브 바이너리나 `app_process` 자바 프로그램)다. `virtmgr`를 띄워 raw 설정으로 VM을 만들고, `PowerManager` 부분 웨이크 락을 잡고, `connectVsock`으로 게스트에 연결해 adb의 `localabstract` 소켓과 잇는다. VM 상태와 발열 이벤트를 PC에 알린다. USB가 끊겨도 VM은 계속 두고 다시 연결을 기다린다.
  5. **배포와 갱신**: 이미지를 `/data/local/tmp`에 올리고 해시로 확인하고, 데이터 디스크를 보존하며 갱신하고, 지울 때 남김없이 지운다.
  6. **PC 쪽 백엔드**: 기기 찾기와 승인 안내, `ADB_BURST_MODE=1`로 띄운 자체 adb 서버(Apache-2.0)나 libusb 위의 ADB 구현, 지금 hvsocket 서비스 포트를 전달 스트림으로 바꾸는 전송 계층, gfxstream 렌더러와 제어 채널이 hvsocket 대신 그 스트림을 읽도록 하는 추상화. 플랫폼 중립이어야 하므로(D13) 전송 계층은 `dsa/host/core/`의 경계 뒤에 둔다.
  7. **수명 주기 연결**: 게스트 Doze는 그대로 쓰고, Freeze는 crosvm `suspend`로 한다. 폰 분리, 발열, 저전력을 호스트 상태로 알린다.
  8. **진단**: 동기 호출 수와 USB 왕복을 재는 추적 구간. 이것으로 위 추정을 실측으로 바꾼다.

### 확인하지 못한 것

- 실제 기기에서의 부팅, USB 왕복, 처리량, 앱 시작 시간. 이 조사에서는 기기를 쓰지 않았다.
- `customPvmfw`로 Snapdragon의 보호 VM에 사용자 커널을 root 없이 띄울 수 있는지.
- shell에서 띄운 crosvm의 `oom_score_adj`와 lmkd의 동작, 각 OEM의 백그라운드 정리(특히 Samsung, Xiaomi)가 shell 프로세스를 건드리는지.
- Pixel 7 이후 각 모델과 Dimensity 기기의 `hypervisor.memory_reclaim.supported` 값.
- AOA와 NCM의 실측 처리량과 지연.

### 결정

결정은 소유자의 몫이다(INTENT를 바꾸는 일이다). 이 조사가 권하는 다음 단계는 기기 하나(Pixel 8 이후나 Exynos 2600)에서 두 가지를 재는 것이다. 하나는 DSA arm64 커널로 crosvm VM을 shell에서 띄우는 것이고, 다른 하나는 adb forward(burst 켬과 끔) 위의 작은 메시지 왕복과 처리량이다. 이 두 수치가 있어야 앱 시작 비용을 계산할 수 있다.

2026-11-08 소유자가 이 백엔드를 정식으로 받아들였다(INTENT_legacy D26, SPEC_legacy FR-33, PROJECT 로드맵). 구현은 M9 뒤에 위의 측정부터 시작한다.

폰의 안드로이드 자체에서 앱을 띄워 PC로 보내는 방식은 하지 않는다. 폰을 잠근 채 쓰려면 잠금을 무시하는 가상 화면이 필요한데, 그 화면은 PC 앞의 누구에게나 그 앱을 잠금 없이 여는 것과 같다. 이 백엔드의 VM은 폰과 별개의 시스템이라 폰의 잠금이 폰의 앱과 데이터를 그대로 지킨다.

### 출처

- AVF 문서: https://source.android.com/docs/core/virtualization , https://android.googlesource.com/platform/packages/modules/Virtualization/+/refs/heads/android17-release/docs/custom_vm.md , https://android.googlesource.com/platform/packages/modules/Virtualization/+/refs/heads/android17-release/docs/getting_started.md
- VSR 의무화: https://www.androidauthority.com/android-15-virtual-machine-mandate-3498428/ , https://x.com/MishaalRahman/status/1887535813811908846
- 칩셋별 Terminal 지원: https://www.androidauthority.com/snapdragon-chips-android-linux-terminal-3608648/ , https://www.androidauthority.com/galaxy-s26-linux-terminal-3645822/ , https://www.androidauthority.com/galaxy-z-flip-7-linux-terminal-3578675/ , https://www.androidauthority.com/samsung-phones-linux-terminal-one-ui-8-5-3652503/ , https://www.sammyfans.com/2026/03/03/not-all-samsung-galaxy-s26-phones-support-androids-linux-terminal/
- Terminal GPU 가속: https://www.androidauthority.com/pixel-10-linux-apps-gpu-acceleration-3608754
- Qualcomm Gunyah: https://blog.lyc8503.net/en/post/android-virtualization-on-snapdragon/ , https://mysupport.qualcomm.com/supportforums/s/question/0D5dK00000G7uG5SAJ/ , https://docs.qualcomm.com/bundle/publicresource/topics/80-70020-3/virtualization.html
- 사용자 빌드의 `vm run`: https://dev.to/besworks/official-linux-terminal-on-android-hkf
- Ferrochrome: https://www.androidpolice.com/google-dashes-our-hopes-of-running-chrome-os-on-android/
- adb 처리량: https://xdaforums.com/t/xiaomi-13-ultra-adb-pull-push-speed-file-transfer-speed-via-usb-cable.4606831/ , https://x.com/fabynou/status/1009201231896563712
- scrcpy 지연(영상 경로, 참고만): https://github.com/Genymobile/scrcpy/pull/646
- Doze 조건: https://developer.android.com/training/monitoring-device-state/doze-standby

## R22. 앱이 그리는 제목 표시줄과 뒤로 가기 키: 시스템과 앱이 주고받는 것 (FR-22, FR-5)

### 확인한 자료
- `frameworks/base`의 고정 커밋 두 개: Android 16(빌드 15581820, `45034f0663f960d9ee5fb0a101a4732b71f6e2f4`)과 Android 17(빌드 16373615, `94b4c163b7dfe5ce3607f7bb8456f9573f7de57d`). `framework-lock.json`이 고정한 커밋이다. `frameworks/native`는 Android 16의 `fcbde2bcff56ca1d7bec9cabf8bdca5e288bf103`.
- 읽은 파일: WM Shell의 `DesktopModeWindowDecoration.java`, `DesktopModeWindowDecorViewModel.java`, `WindowDecoration.java`, `WindowDecorationInsets.kt`, `common/CaptionRegionHelper.kt`, `common/WindowDecorationGestureExclusionTracker.kt`, `extension/TaskInfo.kt`. 코어의 `InsetsSource.java`, `WindowContainerTransaction.java`, `WindowInsetsController.java`, `ISystemGestureExclusionListener.aidl`, `IWindowManager.aidl`, `Activity.java`, `InputMethodManager.java`, `KeyGestureEvent.java`, `InputManager.java`, `data/keyboards/Virtual.kcm`, `Generic.kcm`, `core/res/AndroidManifest.xml`. 서비스의 `WindowManagerService.java`, `PhoneWindowManager.java`, `InputManagerService.java`, `KeyGestureController.java`, `InputGestureManager.java`. 네이티브의 `inputflinger/dispatcher/InputDispatcher.cpp`.

### 방법
- 각 파일을 고정 커밋에서 `android.googlesource.com`의 `?format=TEXT`로 받아 `.scratch/caption-research/a16`, `a17`에 두고 읽었다. 같은 파일을 두 버전에서 비교했다.

### 찾은 것
- **투명한 캡션 요청을 아는 법**: 셸의 `TaskInfo.isTransparentCaptionBarAppearance`는 `taskDescription.topOpaqueSystemBarsAppearance`에 `APPEARANCE_TRANSPARENT_CAPTION_BAR_BACKGROUND`(`1 << 7`)가 있는지 본다. 앱은 `WindowInsetsController.setSystemBarsAppearance`로 이 비트를 켠다. 16과 17이 같다. 에이전트가 이미 상태 표시줄 밝기를 읽는 `getTopOpaqueSystemBarsAppearance`와 같은 값이다.
- **캡션 요소의 자리를 앱에 알리는 법**: 셸은 캡션을 `WindowContainerTransaction.addInsetsSource(token, owner, index, captionBar(), frame, Rect[] boundingRects, flags)`로 태스크의 인셋으로 준다. `boundingRects`는 캡션 요소(왼쪽의 앱 칩, 오른쪽의 단추들)가 차지하는 곳이고(`CaptionRegionHelper.calculateBoundingRectsInsets`, 요소마다 START나 END에 붙은 너비), 앱은 `WindowInsets.getBoundingRects(captionBar())`로 받는다. 16의 `InsetsSource.calculateBoundingRects`는 `captionBar` 형식의 사각형을 창 기준으로 그대로 쓰고, 17은 모든 형식을 프레임 기준으로 바꾼다. 그래서 사각형을 줄 때는 프레임을 태스크의 가로 범위와 같게 두어야 두 버전에서 뜻이 같다. 17은 `InsetsBoundingRect[]`를 받는 형식을 더했지만 `Rect[]` 형식도 남아 있다.
- **앱의 조작 요소와 끌기 자리를 가르는 법**: 셸은 투명 캡션이면 캡션 창을 `INPUT_FEATURE_SPY`로 두고, `ENABLE_ACCESSIBLE_CUSTOM_HEADERS`이면 캡션의 터치 영역을 시스템 자리로만 줄인다(`calculateLimitedTouchableRegion`). 시스템 자리는 캡션에서, 요소의 사각형을 뺀 "꾸밀 수 있는 영역"과 디스플레이의 시스템 제스처 제외 영역이 겹치는 곳("꾸민 영역")을 뺀 나머지다. 제외 영역은 `IWindowManager.registerSystemGestureExclusionListener`로 받는다(`WindowDecorationGestureExclusionTracker`). 곧 앱은 `View.setSystemGestureExclusionRects`로 조작 요소를 알리고, 알리지 않은 곳은 끌기 자리다. 이 등록에는 권한 검사가 없다(`WindowManagerService` 5222행, 17은 5378행). 리스너는 제한을 둔 영역과 제한 전 영역 두 개를 받는다. 제한은 뒤로 제스처를 위한 화면 가장자리 제한이다.
- **뒤로 단추와 키**: `Virtual.kcm`(16과 17이 같다)에서 `ESCAPE`의 기본 동작은 `none`이고, `DEL`은 `ctrl+alt: fallback BACK`뿐이다. 키 하나가 앱에서 처리되지 않으면 `InputDispatcher::afterKeyEventLockedInterruptable`이 정책의 `dispatchUnhandledKey`를 부르고, `InputManagerService.dispatchUnhandledKey`는 먼저 `KeyGestureController.interceptUnhandledKey`를 부른 뒤 키 맵의 대체 키를 만든다. 처리되지 않은 Escape(조합키 없음, 첫 누름)는 그 단계에서 `KEY_GESTURE_TYPE_CLOSE_ALL_DIALOGS`(61)가 되고, 이 동작을 만드는 다른 길은 없다. `PhoneWindowManager`가 이 동작의 처리기로 늘 등록하므로 동작은 처리되고, `InputManager.registerKeyGestureEventListener`(권한 `MANAGE_KEY_GESTURES`, 서명 보호)의 리스너에 전해진다. 주입한 이벤트의 처리 결과는 주입한 쪽에 돌아오지 않는다(`setInjectionResult`는 처리 여부를 담지 않는다).
- **글자 입력란**: `InputMethodManager.createInputConnection`은 입력란이 아닌 뷰에도 입력을 시작하되 연결이 없으면 `fieldId`를 0으로 지운다. 터미널처럼 `TYPE_NULL`로 키를 직접 받는 입력란은 연결이 있다.
- **첫 화면**: `TaskInfo.numActivities`가 태스크의 액티비티 수다. 1이면 맨 아래 액티비티이고, 그때 뒤로는 태스크를 끝내거나 뒤로 보낸다.

### 결정
- 에이전트가 셸의 일을 한다. DSA 게스트에는 SystemUI와 WM Shell의 데스크톱 장식이 없기 때문이다. 투명 캡션 비트를 태스크마다 읽어 보내고, 그런 앱의 `captionBar` 인셋에 호스트의 아이콘 칸과 캡션 단추의 사각형을 `Rect[]`로 주며, 그때 프레임은 태스크의 가로 범위로 둔다. 제외 영역 리스너를 등록해, 띠 안에서 아이콘 칸과 단추 사이에 든 제외 영역을 태스크 기준 사각형으로 보낸다. 호스트는 그 사각형 위를 `HTCLIENT`로, 나머지 띠를 `HTCAPTION`으로 답한다. 게스트에는 뒤로 제스처가 없으므로 제한 전 영역을 쓴다.
- ESC는 Escape로 앱에 보내고, `CLOSE_ALL_DIALOGS` 동작이 오면(1초 안, 가상 키보드, 키가 Escape) 첫 화면이 아닐 때만 뒤로를 보낸다. Backspace는 입력란에 초점이 없고 첫 화면이 아닐 때 Ctrl과 Alt를 더해 보내, 키 맵의 대체 키가 앱이 쓰지 않은 것만 뒤로로 바꾸게 한다. 둘 다 프레임워크가 "앱이 이 키를 쓰지 않았다"고 아는 유일한 자리를 쓴다. 앱이 키를 썼는지를 에이전트가 추측하는 방법(화면 변화 등)은 믿을 수 없다. 키 맵 파일을 이미지에서 바꾸는 방법은 adb와 다른 주입에도 영향을 주고 이미지 빌드를 바꿔야 해서 쓰지 않았다.
- 마우스의 뒤로와 앞으로 단추는 포인터 누름이 아니라 `KEYCODE_BACK`과 `KEYCODE_FORWARD` 키다. 실제 마우스에서 입력 리더가 하는 일과 같고, 단추 아래의 뷰를 누르지 않는다.

### 확인하지 못한 것
- 이 PC에서 아무것도 실행하지 않았다. 특히 `CLOSE_ALL_DIALOGS` 동작이 주입한 Escape에도 오는지, `MANAGE_KEY_GESTURES`가 플랫폼 서명 앱에 실제로 주어지는지, 제외 영역 리스너가 앱 창의 제외 영역을 이 디스플레이에서 보고하는지는 설치한 이미지에서 확인해야 한다.
- Ctrl과 Alt가 붙은 Backspace를 조합키가 없을 때만 처리하는 앱(`hasNoModifiers`를 보는 게임 등)은 그 Backspace를 쓰지 않아 뒤로 가기가 된다. 실제 앱에서 이런 경우가 있는지 확인해야 한다.
- Chrome이 제외 영역으로 탭을 알리는지는 Chromium 소스나 실제 실행으로 확인해야 한다(FR-22의 수동 확인).

## R23. 시스템 화면 디자인을 정적 오버레이로 바꿀 수 있는 곳과 없는 곳 (FR-33, INTENT D30)

### 확인한 자료
- 빌드 15581820(Android 16)과 16373615(Android 17)의 `manifest_<build_id>.xml`이 고정한 커밋. `frameworks/base`는 `45034f06`과 `94b4c163`(`framework-lock.json`과 같다), `packages/apps/Settings`는 `f6ec09af`와 `213829fb`, `packages/apps/DocumentsUI`는 `ca994547`과 `4568ed0b`, `packages/modules/Permission`은 `e86c3ce1`과 `1093eca7`, `packages/modules/IntentResolver`는 `a2ebe651`과 `514e2233`, `external/roboto-fonts`는 `064c5ab9`와 `48287c08`.
- 읽은 파일: SettingsLib의 `CollapsingToolbarBaseActivity`(레이아웃, `values-v31/dimens.xml`, `values-v36/styles_expressive.xml`, `CollapsingToolbarDelegate.java`)와 `SettingsTheme`(`drawable-v36/settingslib_round_background*.xml`, `values-v36/dimens.xml`, `values-v34/colors.xml`, `themes_expressive.xml`, `SettingsPreferenceGroupAdapter.kt`, `SettingsBasePreferenceFragment.kt`), Settings의 `settings_homepage_container.xml`, `search_bar.xml`, `SettingsHomepageActivity.java`, `AndroidManifest.xml`, 프레임워크의 `core/res/res/values`(`colors.xml`, `config.xml`, `styles_device_defaults.xml`, `styles_material.xml`, `strings.xml`, `public-final.xml`)와 `alert_dialog_button_bar_material.xml`, `transient_notification.xml`, `toast_frame.xml`, `libs/androidfw`의 `AssetManager2.cpp`, `LoadedArsc.cpp`, `Idmap.cpp`, `ResourceTypes.cpp`, 각 앱의 `overlayable.xml`, PackageInstaller의 `styles.xml`, IntentResolver의 `styles.xml`, `dimens.xml`, `bottomsheet_background.xml`, `chooser_grid_scrollable_preview.xml`.
- R20에서 받은 APK의 `aapt2 dump resources` 출력(`.scratch/list-bottom-margin/a17/res17.txt`는 Settings 17, `apks/PackageInstaller_res.txt`는 PackageInstaller 16)과 APK 목록.

### 방법
- 각 파일을 고정 커밋에서 `?format=TEXT`로 받아 `.scratch/system-ui/`에 두고 16과 17을 비교했다. 오버레이가 바꾸는 리소스의 이름과 구성(qualifier)을 소스와 덤프에서 맞춰 보았다. 이 PC에서는 이미지를 만들거나 실행하지 않았다.

### 찾은 것
- **오버레이 값이 쓰이는 조건**: `AssetManager2::FindEntry`는 오버레이 값의 구성이 대상 값의 구성과 같거나 더 나을 때만 오버레이 값을 쓴다. SettingsLib의 그림과 값은 `-v36`, `-v31` 폴더에 있다. Settings 17은 minSdk 때문에 덤프의 구성이 `()`로 나오지만 16은 확인하지 못했다. 그래서 오버레이도 같은 `-v36`, `-v31` 폴더에 둔다. 이전 Settings 오버레이의 뒤로 아이콘은 `drawable`에 있었으므로, 대상이 `v36`으로 남은 빌드에서는 밝은 테마에서 쓰이지 않았을 수 있다. 같은 이유로 `drawable-v36`으로 옮겼다.
- **오버레이 안의 참조**: 오버레이 패키지는 동적 패키지로 올라간다(`LoadedArsc.cpp`의 `PROPERTY_OVERLAY | PROPERTY_DYNAMIC`). 그래서 리소스 맵에 없는 오버레이 자신의 리소스(검색 아이콘 등)는 오버레이 안에서 풀린다. 리소스 맵에 있는 id와 속성은 `OverlayDynamicRefTable`이 대상의 id로 바꾸고, `ResXMLParser::getAttributeNameResID`도 이 표를 거치므로 오버레이 레이아웃의 `app:` 속성 이름도 대상의 속성이 된다. 리소스 맵이 없는 프레임워크 오버레이는 이름으로만 맞추므로, 그 레이아웃은 프레임워크의 id를 `@*android:id/...`로 직접 쓴다.
- **큰 제목**: SettingsLib의 펼침형 툴바 레이아웃 두 개(`settingslib_expressive_collapsing_toolbar_content_layout`, `settingslib_expressive_support_toolbar_layout`)는 레이아웃 안에서 `app:expanded="false"`라고 쓴다. 16과 17이 같다. 그래서 하위 화면은 큰 제목을 접은 채 연다. 이 속성은 스타일이나 값이 아니고, 레이아웃이 SettingsLib의 다른 레이아웃을 `include`하므로 오버레이로 바꾸려면 그 레이아웃들까지 대신해야 한다. 툴바 높이는 `settingslib_toolbar_layout_height`(179 dp, `values-v31`)이고 툴바는 `?attr/actionBarSize`(AppCompat의 56 dp, 가로 창 48 dp)다.
- **설정 첫 화면**: `settings_homepage_container`에는 제목이 없고 앱 바에 검색창만 있다. 16과 17이 같다. `SettingsHomepageActivity`는 `screenSize`를 스스로 처리하므로 창 크기가 바뀌어도 레이아웃을 다시 만들지 않는다. 코드가 id로 찾는 뷰는 `app_bar_container`, `search_action_bar`, `search_bar_title`, `suggestion_content`, `contextual_cards_content`, `main_content`, `homepage_container`, `main_content_scrollable_container`, `settings_homepage_container`다.
- **카드**: SettingsLib의 그룹 배경은 바깥 모서리를 `settingslib_preference_corner_radius`(20 dp)로, 안쪽 모서리를 4 dp로 둥글게 하고, `MarginItemDecoration`이 행 아래에 2 dp(`settingslib_expressive_space_extrasmall1`)를 둔다. 그 2 dp 값은 다른 여백에도 쓰이므로 바꾸지 않았다.
- **색**: SettingsLib과 Material 3 앱의 색은 프레임워크의 `system_*_light`, `system_*_dark` 값으로 간다. DSA 게스트에는 SystemUI의 테마 서비스가 없으므로 이 기본값이 모든 앱의 색이다. 오버레이가 바꾸는 이름은 모두 16과 17의 `colors.xml`에 있다.
- **겹쳐 쓸 수 있는 것**: DocumentsUI, PermissionController, IntentResolver는 `<overlayable>`을 선언한다. DocumentsUI는 `force_material3`과 몇 가지 색과 글꼴 이름만, PermissionController는 대화상자 스타일과 설정 값만, IntentResolver는 몇 가지 크기와 색만 연다. PermissionController의 목록 배경(SettingsLib의 `settingslib_round_background*`)은 열려 있지 않다. Settings와 PackageInstaller는 선언하지 않는다. 공유 시트의 제목은 프레임워크의 `TextAppearance.DeviceDefault.WindowTitle`이고 시트의 모서리는 `config_bottomDialogCornerRadius`(16 dp)다.
- **토스트**: Android 11부터 R 이상을 대상으로 하는 앱의 글자 토스트는 `NotificationManagerService`가 `StatusBarManagerService.showToast`로 SystemUI에 그리게 한다. DSA 게스트에는 SystemUI가 없으므로 이 토스트는 어디에도 그려지지 않는다(소스로 확인, 기기에서 확인하지 않음). 앱이 스스로 그리는 토스트(Q 이하 대상, `transient_notification`)만 오버레이가 바꿀 수 있다. (2026-11-15 고침: 소유자 PC에서 그려지지 않음을 확인했다. 까닭은 받는 쪽이 없어서가 아니라, 상태 표시줄로 등록된 에이전트가 `showToast`를 받고도 그리지 않아서다. FR-38부터 에이전트가 같은 `transient_notification` 레이아웃으로 그리므로 이 오버레이가 글자 토스트에도 적용된다. R48.)
- **글꼴**: 이미지의 `sans-serif`는 `external/roboto-fonts`의 Roboto(가변 글꼴, 3.005)이고, 저장소의 NOTICE는 Apache-2.0이다. 17의 저장소에는 `MODULE_LICENSE_OFL`도 있다. 굵기 700은 `textStyle="bold"`로 쓸 수 있다.

### 결정
- 오버레이 여섯 개를 `/vendor/overlay`에 정적으로 둔다: 프레임워크(색, 대화상자와 시트의 모서리, 나란한 버튼, 토스트, 굵은 제목), Settings(카드, 큰 제목, 첫 화면), DocumentsUI(`force_material3`), PermissionController(권한 대화상자의 굵은 제목), PackageInstaller(굵은 제목), IntentResolver(공유 시트의 제목 크기). 모두 이미지의 framework-res로 만들고, 만들기 전에 대상 앱의 리소스 표에 바꿀 이름이 다 있는지 확인한다. 두 리소스 표의 SHA-256을 오버레이의 `assets/dsa-overlay.json`에 남기고, `check-image.py`가 이미지의 표와 비교한다. 서명이 바꾸지 않는 것은 APK가 아니라 리소스 표이므로 표의 해시를 쓴다.
- 오버레이로 안 되는 것은 앱 안에서 고친다. Settings.apk의 컴파일된 툴바 레이아웃 두 개는 `expanded`를 테마 값(`?attr/expanded`)으로 바꾼다. 앱 바의 테마 오버레이 `SettingsLibTheme.CollapsingToolbar.Expressive`(Material 테마 위의 빈 스타일)를 Settings 오버레이가 `values-v36`에서는 거짓, `values-h600dp-v36`에서는 참으로 대신한다. 그래서 낮은 창은 처음부터 접히고 높은 창은 펼쳐 연다. 툴바 영역을 툴바와 같은 높이로 줄이는 방법은 쓰지 않았다. Material의 `CollapsingToolbarLayout`은 펼침 비율을 `|offset| / (높이 - 최소 높이)`로 구하므로 두 값이 같으면 0으로 나누게 된다. 첫 화면은 `layout-h600dp` 레이아웃에만 큰 제목을 둔다. PermissionController.apk의 컴파일된 그룹 배경은 Settings 카드와 같은 모서리(바깥 26 dp, 안쪽 0)로 바꾼다.
- 오버레이가 대상의 리소스를 이름으로 가리키려면 그 리소스를 리소스 맵에 넣어야 하고, 그러면 대상의 값을 대신하게 된다. 그래서 Material 테마(`Theme.MaterialComponents.DayNight`)는 시계(`-watch`)에서만 맞는 대역으로 맵에 넣는다. 오버레이에 맞는 구성이 없으면 `FindEntry`가 대상의 값을 그대로 쓰므로, 참조는 Settings의 스타일로 풀린다.
- 행 사이의 2 dp는 그대로 두고 안쪽 모서리를 각지게 해서, 그 틈이 카드 안의 구분선이 되게 한다.
- 수용 기준 2와 3은 이미지 테스트의 Android 17 x86_64 부팅 확인에서 본다(`dsa/host/platform/linux/tests/system_screens.rs`). 개발자 모드의 adb로 `uiautomator dump`와 `screencap`을 읽는다.

### 대가와 남은 것
- 첫 화면은 창 크기가 바뀌어도 레이아웃을 다시 만들지 않으므로, 600 dp를 넘나들게 크기를 바꾼 창은 화면을 다시 열 때까지 처음의 상태를 지킨다.
- DocumentsUI의 레이아웃은 겹쳐 쓸 수 없으므로 파일 선택기에는 큰 제목 영역이 없다. 색과 Material 3의 둥근 모양만 바뀐다. 큰 제목을 넣으려면 DocumentsUI의 레이아웃 코드를 고쳐야 한다.
- PermissionController는 앱 바의 테마 오버레이를 `<overlayable>`에 열지 않아, 권한 화면은 SettingsLib대로 큰 제목을 접은 채 연다. 높은 창에서 펼쳐 열려면 그 앱의 레이아웃이나 코드를 고쳐야 한다.
- 소유자에게 따로 보고할 것: SystemUI가 없는 게스트에서는 앱의 글자 토스트가 보이지 않는다. 호스트 알림 등으로 보여 주는 것은 새 요구사항이다. (2026-11-15: 소유자가 호스트 알림이 아니라 그 앱의 창 안에 그리기로 정했다. FR-38, R48.)

### 확인하지 못한 것
- 이미지를 만들거나 부팅하지 않았다. aapt2가 오버레이를 받아들이는지, idmap2가 각 오버레이를 받아들이는지(`adb shell cmd overlay list`), 오버레이 레이아웃의 `app:` 속성이 실제로 Settings의 속성으로 읽히는지, 컴파일된 레이아웃을 고친 Settings와 PermissionController가 그대로 뜨는지는 develop의 이미지 테스트가 처음 확인한다.
- Android 16 Settings의 덤프는 없었다. 16의 이름은 소스로만 확인했고, 이미지 빌드가 대상 리소스 표로 다시 확인한다.
- 밝은 테마와 어두운 테마에서 Settings, 파일 선택기, 권한 대화상자가 같은 규칙을 따르는지는 수동 확인이다(FR-33의 네 번째 수용 기준).

### 2026-11-22 덧붙임: 오버레이 밖에서 고친 것
- Settings, PermissionController, PackageInstaller, IntentResolver를 DocumentsUI(FR-40)처럼 Framework build의 트리에서 이미지의 고정 커밋(위 매니페스트의 커밋과 같다)으로 패치해 빌드하고, `make-image.py`가 게시된 APK 자리에 둔다(PermissionController는 권한 APEX 안). `check-image.py`는 각 화면의 기록이 `dsa/apps`의 고정 커밋과 패치와 맞는지 본다. 패치는 `dsa/apps/<앱>/patches`, SettingsLib의 패치는 `dsa/apps/settingslib/patches`에 있고, 한 패치가 16과 17 원본 모두에 `--fuzz=0`으로 붙는 것을 이 PC에서 `patch --dry-run`으로 확인했다(빌드는 하지 않았다).
- 위 "대가와 남은 것"의 세 항목 가운데 둘이 풀린다. PermissionController의 권한 화면은 SettingsLib의 `CollapsingToolbarDelegate`가 창 높이 600 dp를 기준으로 큰 제목을 펼치거나 접어 연다(같은 액티비티의 하위 화면도 같다). Settings 첫 화면은 창 높이가 600 dp를 넘나들 때만 액티비티를 다시 만들어 `layout-h600dp`가 바뀐다. DocumentsUI의 큰 제목은 FR-40가 이미 넣었다.
- 그 밖에 SettingsLib의 큰 제목과 접힌 제목을 굵게(가변 글꼴 굵기 포함) 하고 접힐 때 줄어들게(`scale`) 했다. PackageInstaller는 Material 3 대화상자(둥근 대화상자, 나란한 버튼)를 늘 쓰고 제목이 굵다. 권한 대화상자의 제목이 굵고, 버튼이 이미지에 없는 글꼴 대신 시스템 글꼴을 쓴다. 공유 시트 제목이 굵다. 컴파일된 APK 편집과 오버레이는 그대로 두고, 오버레이는 새 APK를 대상으로 만든다.
- 같은 날 덧붙임: SettingsLib의 그룹 배경을 카드로 바꿨다. 밝은 테마는 가장 낮은 표면 컨테이너, 어두운 테마는 높은 표면 컨테이너 색이고, 바깥 모서리 26 dp, 안쪽 6 dp, 그룹 제목 위 여백 28 dp다. 누른 행은 모서리가 바깥 반지름으로 바뀌고(선택자의 페이드), 스프링 모양의 경로 보간으로 조금 눌렸다 돌아온다. 프레임워크 애니메이터는 스프링 물리가 아니라 경로를 받으므로 스프링 응답을 경로로 그렸다. 그룹 제목은 굵은 강조색이다. 권한 대화상자의 세 버튼은 나란히 두기에 길어 세로로 두고, 각각 둥근 전체 폭의 톤 버튼으로 바꿨다. 시스템 화면은 Framework build에서 services.jar와 다른 러너("screens" 부분)에서 빌드한다. PermissionController의 Android.bp(고정 커밋)는 모듈 이름이 `PermissionController`이고 `apex_available`에 플랫폼과 `com.android.permission`을 둔다. 그래서 APEX 변형(`android_common_apex<min_sdk>`, 또는 APEX 이름)이 없으면 같은 소스의 플랫폼 변형(`android_common`)을 쓴다. 변형 이름은 트리의 ninja 대상에서 처음 확인된다.
- 같은 날 덧붙임: 패치한 SettingsLib이 정하는 것(카드 그림 네 개, 모서리 반지름, 카드 색, 그룹 사이 여백, 그룹 제목, 큰 제목과 접힌 제목의 스타일)은 Settings 오버레이와 PermissionController의 컴파일된 편집에서 뺐다. 오버레이가 이 값을 대신하면 소스의 값이 기기에 나오지 않기 때문이다. 남긴 것은 소스가 다루지 않는 것이다: 첫 화면의 큰 제목 레이아웃, 뒤로 아이콘, 창 높이에 따른 앱 바의 테마 값, 목록 끝의 여백, Bluetooth와 밝기 편집. `check-image.py`(`system_screen_override_problems`)가 그 목록을 덮어쓰는 오버레이 리소스나 편집이 없는지 본다.
- 확인하지 못한 것: 이 APK들이 트리에서 빌드되는지, PermissionController의 APK 대상 이름(`apk_pattern`)이 맞는지, 바꾼 앱이 뜨고 보기에 D30을 따르는지는 develop의 Framework build와 이미지 테스트, 소유자의 수동 확인이 처음 본다.

## R24. v0.1.9 실기 시험의 실패: GPU 리셋 뒤 프레임워크 재시작, 남은 창, 두 번째 태스크의 강제 종료 (NFR-5, FR-3, FR-14, FR-21, FR-26)

### 확인한 자료
- 소유자 PC(Samsung Galaxy Book NT960XGP, Intel Arc, Windows 11 x64)에 설치한 DSA 0.1.9와 Android 17 이미지 `17.0.0-16373615-9`(고친 프레임워크 `17-1cda471fb363`). 2026-11-08 20:49 ~ 21:03 KST.
- `dsa logs collect`가 만든 묶음(`.scratch/rel-0.1.9/diag.zip`): `android/logcat.txt`(2,109줄), `android/dumpsys.txt`, `host/dsa-wm.log`, `host/dsa-hostd.log`, `host/dsa-app-window.log`, `host/android-console.log`(게스트 콘솔, 6,078줄).
- 창 캡처(`after-tap.png`, `click1..5.png`, `tap1..5.png`), 시험 스크립트(`click.ps1`, `uia.ps1`, `toast.ps1`), 설치 로그(`install2.log`), 응용 프로그램과 시스템 이벤트 로그, `%LOCALAPPDATA%\CrashDumps`.
- Android 17 `frameworks/native` `ae266dc`의 RenderEngine 소스, gfxstream `d047a57`의 `DeviceOpTracker.cpp`와 `FrameBuffer.cpp`, WiX 5.0.2의 부트스트래퍼 API.

### 방법
- 게스트 시각과 호스트 시각을 맞추었다. logcat의 이벤트 37001은 벽시계와 부팅 뒤 시간을 함께 적으므로(11:59:54.524에 409.844 s), 게스트 콘솔의 부팅 뒤 시간을 벽시계로 바꿀 수 있다. 호스트의 오디오 닫힘(11:59:55.489)이 audioserver 재시작과 같은 순간이라 보고, 게스트 시계가 호스트보다 약 1.7 ~ 2.0 s 빠르다고 잡았다. 설정 앱 강제 종료(게스트 11:54:21.952)와 호스트의 VkDevice 정리(11:54:19.950)도 같은 차이를 준다.
- 이 PC에서는 아무것도 실행하지 않았다. 로그와 이벤트 로그만 읽었다.

### 찾은 것
- **GPU 리셋과 프레임워크 재시작**: 렌더러가 11:59:54.692 UTC에 게스트의 `vkQueueSubmit`에서 `VK_ERROR_DEVICE_LOST`를 받았다. 렌더러는 끝나지 않았고(R18의 패치 0015), 장치 넷에 손실을 알리고 두 장치를 정리했다. 시스템 이벤트 로그에 TDR 기록(4101)은 없다(R18과 같다). 게스트 콘솔에서는 약 0.5 s 뒤(부팅 뒤 412.46 s) `Service 'surfaceflinger' (pid 677) received SIGSEGV`이고, init이 `onrestart`로 zygote를 끝내 프레임워크 전체가 다시 시작했다. abort가 아니라 SIGSEGV이므로 패치가 경고로 바꾼 `LOG_ALWAYS_FATAL` 자리는 아니다. 그 직전(412.165 s) 셸(uid 2000)의 프로세스 하나가 gralloc을 처음 열었다.
- **스택이 없는 이유**: SurfaceFlinger의 tombstone은 묶음에 없다. 세 가지가 겹쳤다. (1) 에이전트가 dropbox를 읽지 못했다(`Neither user 10068 nor current process has android.permission.READ_DROPBOX_DATA`). Android 11부터 dropbox는 READ_LOGS와 사용 통계 말고도 이 권한을 요구한다. (2) Cuttlefish의 센서 멀티 HAL이 5초마다 abort하며 crash 버퍼와 main 버퍼를 약 70줄씩 채웠다. logcat의 main 버퍼는 12:03 무렵의 것만 남았고, 그 tombstone도 몇 분 만에 순번이 돌아 덮였다. (3) 시험 스크립트의 `logcat -c`. 그래서 SurfaceFlinger가 어디서 죽었는지는 이 묶음으로 알 수 없다.
- **센서 HAL**: Android 17의 Cuttlefish는 센서 멀티 HAL을 APEX가 아니라 vendor 파일로 둔다(`bin/hw/android.hardware.sensors-service.multihal`, `etc/init/android.hardware.sensors-service-multihal.rc`, `lib64/hw/android.hardware.sensors@2.1-impl.cuttlefish.so`, `etc/sensors/hals.conf`). 이미지는 APEX 둘과 VINTF 조각만 지웠으므로 init이 이 서비스를 계속 띄웠고, 하위 HAL이 Cuttlefish의 센서 제어 소켓을 찾지 못해 abort했다(`Could not connect to sensors control: No such file or directory`).
- **렌더러의 경고**: `had a waitable pending for -21043 milliseconds. Leaking object.`는 GPU 작업이 멈춘 표시가 아니다. `DeviceOpTracker::PollAndProcessGarbage`는 장치를 쓸 때만 쓰레기를 보고, 5초보다 오래된 것은 끝났는지와 상관없이 새게 두며, 나이를 `timepoint - now`로 거꾸로 적는다. 그 장치를 한동안 아무도 쓰지 않으면 매번 펜스나 세마포어 하나가 샌다. `openColorBuffer cb handle -2147483645 not found`도 오류가 아니다. 게스트의 gralloc(패치 0002)은 공유 ColorBuffer(맨 위 비트가 켜진 핸들)를 먼저 열어 보고, 없으면 만든다. 그 첫 열기마다 렌더러가 오류를 적었다. 둘 다 장치 손실의 원인으로 보이지 않는다.
- **남은 창(FR-3)**: 프레임워크가 다시 시작하자 에이전트도 끝났다(`dsa-hostd.log`의 "the agent is gone", 이어서 "connected"). 서비스의 태스크 표는 에이전트의 보고로만 바뀌는데, 연결이 끊긴 것은 태스크를 지우지 않았다. 그래서 설정 창은 마지막 프레임(가동 시간 06:52)을 보였고, `dsa tasks`는 태스크 6을 초점이 있는 채로 보였으며, 클릭과 접근성 동작은 없는 태스크로 갔다.
- **UI Automation Invoke(FR-18)**: Invoke 일곱 번은 모두 21:01:59 ~ 21:02:34에, 곧 재시작 뒤에 있었다. 앱 창 로그가 일곱 번 모두 "the screen changed; the node is no longer there"라고 적었다. 끝난 태스크의 노드에 보낸 동작이다. 재시작 전의 Invoke는 없었으므로 Invoke 자체의 결함은 찾지 못했다. 한 번의 Invoke에 결과 줄이 두 번씩 남은 것은 따로 살펴야 한다.
- **두 번째 설정 태스크와 강제 종료**: `am start -a android.settings.DEVICE_INFO_SETTINGS`가 태스크 5를 만들고(게스트 11:54:21.795), 115 ms 뒤 에이전트가 태스크 4와 5를 `removeTask`로 지웠다(`remove-by-pid#2440`). 에이전트가 태스크를 지우는 길은 호스트의 `CloseTask`뿐이다. 이어서 에이전트의 닫힌 앱 정리(`ClosedApps`)가 창이 하나도 없게 된 설정 앱을 끝냈다(`stop com.android.settings due to from pid 2440`). 그 정리는 설계대로다. 원인은 그 앞이다. 창 관리자는 앱 창 프로그램과의 연결이 끝나면(`ManagerEvent::Gone`) 그 창들을 사용자가 닫은 것으로 치고 `CloseTask`를 보낸다. 같은 순간 창 관리자는 태스크 4의 프레임을 500 ms 안에 보이지 못했다고 적었고, 앱 창 로그와 창 관리자 로그에는 연결이 끝난 까닭이 없다. 이벤트 로그와 CrashDumps에 앱 창 프로그램의 충돌 기록은 없다. 곧 프로그램은 조용히 끝났다. 조용히 끝나는 길은 셋이다. 창 관리자가 연결을 닫은 경우(창 관리자의 수신 오류가 로그 없이 연결을 끝낸다), 앱 창의 UI 스레드에 깨우는 메시지를 넣지 못한 경우(그것을 UI 스레드가 끝난 것으로 쳤다), 프레임을 보였다는 답을 보내지 못한 경우다. 어느 쪽이었는지는 로그로 가를 수 없다.
- **20:54:52의 "kill all background"**: 창이 하나도 없게 된 30초 뒤 에이전트가 Doze에 들어가며 `deviceidle force-idle deep`과 `activity kill-all`을 불렀다(이벤트 34000의 `s:shell`, 34009 `deep`). 캐시된 프로세스만 끝나는 설계된 동작이다(INTENT D7).
- **이미지 배포의 판(FR-14)**: 릴리스 워크플로는 `inputs.json`의 수동 `revision`으로 판을 정하고, 같은 태그가 있으면 `gh release upload --clobber`로 파일을 바꿔 넣었다. 그래서 새 이미지가 `-9`로 다시 나갔다.
- **설치 프로그램의 판**: CI의 실제 설치 프로그램은 게시된 최신 판보다 한 단계 높은 판(0.1.9)으로 만들고, 같은 판의 릴리스가 그것을 대신한다고 보았다. 그런데 Burn이 MSI를 `REINSTALLMODE="muso"`로 실행했다(`install2.log`). 명령줄의 속성이 패키지의 `REINSTALLMODE=amus`보다 우선하고, `o`는 판이 같은 파일을 두므로 릴리스가 CI 빌드의 파일을 거의 바꾸지 않았다. WiX 5의 부트스트래퍼 API는 `OnPlanMsiPackage`의 `FileVersioning`으로 이 글자를 고르게 한다.
- **토스트(R23)**: logcat과 dumpsys에 토스트의 흔적은 없다. `NotificationManagerService`는 SystemUI가 없을 때 글자 토스트를 버린다고 따로 적지 않는다. 확인하려면 탭 바로 뒤에 `adb shell dumpsys notification`의 `Toast Queue`를 읽는다. 큐에 기록이 있고 `dumpsys window windows`에 토스트 창이 없으면, 기록은 받았지만 아무도 그리지 않은 것이다.

### 결정
- 이미지: 센서 HAL을 DSA 것으로 바꿀 때 plain 파일로 둔 다른 센서 서비스와 하위 HAL 목록도 지운다(`make-image.py`의 `cuttlefish_sensors_file`). `check-image.py`는 그런 파일이 남은 이미지를 거절한다.
- 에이전트: `READ_DROPBOX_DATA`를 요청하고 특권 권한 목록에 넣어, 묶음에 tombstone이 들어가게 한다.
- 렌더러: 패치 0016은 끝난 쓰레기를 지우고 아직 끝나지 않은 것만 새게 두며 나이를 바로 적는다. 패치 0017은 공유 ColorBuffer의 첫 열기 실패를 오류로 적지 않는다.
- 서비스: 게스트가 에이전트가 끝났다고 알리면 그 에이전트가 보고한 태스크를 모두 지운다. 그래서 창이 닫히고, 새 프레임워크가 같은 번호를 다시 주어도 새 태스크로 다룬다. 에이전트만 끝난 경우에는 다음 에이전트가 태스크를 다시 보고해 창이 다시 열린다.
- 앱 창 프로그램: 깨우는 메시지를 넣지 못해도 명령은 채널에 남고 UI 스레드의 타이머(200 ms)가 가져간다. UI 스레드가 끝났을 때만 프로그램이 끝난다. 앱 창과 창 관리자는 연결이 끝난 까닭과, 창이 열린 채 프로그램이 끝나 태스크가 끝나는 일을 로그에 남긴다.
- 이미지 배포: 워크플로가 게시된 태그를 읽어 같은 빌드와 아키텍처의 가장 높은 판보다 하나 높은 판을 고르고(`make-image.py --next-revision`), 그 판으로 이미지를 만든다(`--revision`). 이미 있는 태그에는 올리지 않고 실패한다. 이미지의 빌드 번호가 AOSP 빌드 번호 × 100 + 판이므로 판은 99까지다.
- 설치 프로그램: 설치 화면(`SetupApplication.OnPlanMsiPackage`)이 `FileVersioning`을 `All`로 정해, Burn이 `a`를 넣는다. 설치 시험이 Burn 로그에서 이를 확인한다.

### 대가와 남은 것
- 에이전트만 끝나고 앱은 살아 있는 경우에도 창이 닫혔다가 다시 열린다. 그 경우는 드물고, 끝난 태스크의 창이 남는 것보다 낫다고 보았다.
- 앱 창 프로그램이 창을 연 채 끝나면 지금도 그 태스크가 끝난다. 작업 관리자의 "프로세스 끝내기"와 충돌을 가를 수 없기 때문이다. 충돌로 끝난 경우에는 창 프로그램을 다시 띄워 창을 다시 여는 쪽이 낫지만, 이것은 동작을 바꾸는 일이라 소유자의 결정이 필요하다.

### 확인하지 못한 것
- SurfaceFlinger가 GPU 리셋 뒤 SIGSEGV로 끝난 자리. 다음 실기 시험의 묶음에 tombstone이 들어와야 고칠 곳을 알 수 있다. 그 전에는 D28의 수동 기준(GPU 리셋 뒤 system_server의 pid가 바뀌지 않는다)을 충족한다고 말할 수 없다.
- 두 번째 태스크를 열 때 앱 창 프로그램이 끝난 정확한 길. 이번 수정 뒤의 로그가 그 까닭을 적는다.
- 리셋 자체의 원인(Intel 드라이버의 엔진 리셋을 부른 게스트 명령). 렌더러 로그는 어느 게스트 프로세스의 제출인지 적지 않는다.
- 위의 모든 수정은 이 PC에서 빌드하거나 시험하지 않았다. `dsa-host-core`와 `dsa-host-windows`의 clippy와 설치 화면의 `dotnet build`만 `scripts/compile-check.ps1`로 확인했고, 시험과 이미지, 렌더러, 에이전트 빌드는 develop의 CI가 처음 확인한다.

## R25. 앱의 소리와 MediaCodec이 안 되던 까닭: memfd의 MLS 제약과 코덱 저장소의 설정 거절 (PR-4, FR-26, 이슈 #387)

### 확인한 자료
- 이슈 #387: Android 17 이미지 `17.0.0-16373615-9`, 게스트 커널 6.18.54.1-dsa(KernelSU를 넣은 커널과 원래 커널 모두). 첨부한 `dsa-wm.log`(1,467줄)는 열 번 남짓 연 오디오 스트림이 모두 `0 frames received`로 닫혔음을 보인다.
- 소유자 PC의 0.1.9 묶음(`.scratch/rel-0.1.9/diag.zip`)의 `host/dsa-wm.log`, `android/logcat.txt`, `host/android-console.log`. 같은 증상(`audio stream primary closed (the guest closed it): 0 frames received`)과, 부팅마다 남는 `scontext=u:r:hal_sensors_default:s0 tcontext=u:object_r:system_server_tmpfs:s0 tclass=file` 거절이 있다.
- Android 16 입력(`aosp_cf_x86_64_only_phone` 15581820)의 `plat_sepolicy.cil`, `vendor_sepolicy.cil`, `ashmem_compat_memfd_context.txt`.
- AOSP 소스(gitiles, 2026-11-08): `system/sepolicy`의 `android16-release`, `android16-qpr2-release`, `android17-release`(`private/mls`, `te_macros`, `app.te`, `audioserver.te`, `mediaserver.te`, `mediaextractor.te`, `system_server.te`, `hal_sensors.te`, `hal_codec2.te`), `system/core`의 `libcutils/ashmem-dev.cpp`(세 갈래), `frameworks/av` `android16-qpr2-release`의 `C2Store.cpp`, `C2DmaBufAllocator.cpp`, `CCodecBufferChannel.cpp`, `CCodec.cpp`, `hal/client/client.cpp`, `hal/aidl/Configurable.cpp`, `module/codecserviceregistrant/CodecServiceRegistrant.cpp`.

### 방법
- 정책은 컴파일한 CIL을 읽어 규칙과 MLS 제약을 대조했다. 코덱은 이슈의 로그 줄을 소스에서 찾아 거꾸로 따라갔다.
- 이 PC에서는 아무것도 실행하지 않았다. 이미지도 정책도 빌드하지 않았다.

### 찾은 것
- **소리**: DSA의 커널에는 ashmem이 없어 이미지가 `sys.use_memfd=true`로 공유 메모리를 memfd로 만든다. memfd는 만든 도메인의 tmpfs 타입을 받는다(audioserver가 만든 트랙의 컨트롤 블록은 `audioserver_tmpfs`, 수준 `s0`). 앱은 자기 MLS 수준(`s0:c149,c256,c512,c768` 같은 범주)에서 돈다. `private/mls`는 수준이 낮은 파일에 쓰기를 `l1 eq l2`이거나 대상 타입이 `mlstrustedobject`일 때만 허락한다. binder는 옮기는 fd마다 받는 쪽의 read와 write를 확인하므로, 컨트롤 블록을 실은 응답 전체가 거절되고 `AudioTrack`은 "Could not get control block"(-20, NO_INIT)으로 실패했다. 플랫폼 정책은 `appdomain audioserver_tmpfs`를 이미 허락하지만 제약은 allow 규칙으로 풀리지 않는다. 신고자의 KernelSU 규칙이 듣지 않은 까닭이다. `system_server_tmpfs`는 같은 까닭으로 `mlstrustedobject`이고, `audioserver_tmpfs`, `mediaserver_tmpfs`, `mediaextractor_tmpfs`, `cameraserver_tmpfs`는 아니다. 휴대전화는 `/dev/ashmem`(`ashmem_device`, `mlstrustedobject`)을 쓰므로 이 길을 지나지 않는다.
- **타입 규칙**: Android 17은 memfd의 공유를 `memfd_file` 클래스 규칙으로만 준다(`appdomain audioserver:memfd_file`, `mediaserver mediaextractor:memfd_file`, `system_server audioserver:memfd_file`, `audioserver appdomain:memfd_file` 들). 이 클래스는 커널과 정책의 `memfd_class` 정책 능력이 함께 있어야 쓰이고, Android 17의 `policy_capabilities`에는 그것이 없다. 신고자의 거절도 `file` 클래스의 `audioserver_tmpfs`다. 그래서 같은 짝의 `file` 규칙이 tmpfs 타입에 없다. 신고자의 `mediaserver mediaextractor_tmpfs` 거절이 그 하나다.
- **libcutils**: Android 16 QPR2의 정책에는 모든 도메인이 쓸 수 있는 `ashmem_compat_memfd` 타입과 `tmpfs_domain`의 `relabelfrom`이 있지만, `android16-qpr2-release`와 `android17-release`의 `ashmem-dev.cpp`는 memfd의 레이블을 바꾸지 않는다. Android 17의 libcutils는 `sys.use_memfd`가 없으면 `memfd_class` 능력, vendor API 202604 이상, 앱의 target SDK 37 이상일 때만 memfd를 쓴다. DSA는 그 속성을 켜므로 모든 프로세스가 memfd를 쓴다.
- **센서**: 프레임워크의 센서 서비스(system_server)가 이벤트 큐와 웨이크 락 큐를 memfd로 만들어 `ISensors.initialize`로 넘긴다. Android 16과 17의 정책에는 `hal_sensors`가 system_server의 memfd를 쓰는 규칙이 없다(17은 앱과 `hal_allocator`의 `memfd_file`만 준다). 그래서 부팅마다 그 호출이 거절되었고 DSA의 센서 HAL은 이벤트를 쓸 큐를 받지 못했다. 둘 다 `s0`이므로 MLS 제약은 없다.
- **MediaCodec**: `CCodec::allocate`는 `IComponentStore/default`가 있으면 그것을 앱 프로세스의 선호 저장소로 정한다(`media.swcodec`의 `CodecServiceRegistrant`도 같다). Cuttlefish에는 그런 저장소가 없었고, DSA의 `dsa-codec2`가 처음으로 그 이름을 쓴다. `C2DmaBufAllocator`는 선호 저장소에 `C2StoreDmaBufUsageInfo`의 지원 값을 묻고, 답이 `C2_OK`이면 할당마다 그 매개변수를 `config`하는 매퍼를 단다. 그 `config`가 실패하면 할당이 실패한다(`newLinearAllocation`의 `if (ret && ret != C2_NO_INIT) return ret`). `dsa-codec2`의 저장소는 `querySupportedValues`에 필드마다 `C2_BAD_INDEX`를 적고 전체로는 `C2_OK`를 돌려주었으며(플랫폼의 `C2InterfaceHelper`도 그렇게 답한다), `config`는 모두 `C2_BAD_INDEX`로 거절했다. 그래서 입력 기본 풀의 `fetchLinearBlock`이 모두 실패했고 `start: cannot allocate memory at all`, NO_MEMORY가 났다. SELinux와 상관이 없어 permissive에서도 같았고, 소프트웨어 디코더도 같은 앱 쪽 할당을 쓰므로 함께 실패했다. 플랫폼의 저장소(`C2PlatformComponentStore`)는 `ion-usage`와 `dmabuf-usage`를 선언하고 답한다.
- **코덱의 memfd**: `mediaswcodec`과 `mediacodec`(dsa-codec2)에는 tmpfs 타입이 없어 그 memfd(버퍼 풀 연결의 큐)가 plain `tmpfs`였다. 앱은 그것을 매핑할 규칙도 없고, MLS 수준 때문에 쓸 수도 없다. Android 17은 `appdomain hal_codec2:memfd_file`을 준다.

### 결정
- `memory.cil`: `audioserver_tmpfs`, `mediaextractor_tmpfs`, `mediaserver_tmpfs`, `cameraserver_tmpfs`를 `mlstrustedobject`에 넣고, Android 17의 `memfd_file` 규칙과 같은 짝을 tmpfs 타입의 `file` 규칙으로 준다. 코덱 서비스의 memfd에는 `dsa_codec2_tmpfs`를 주고(`mediaswcodec`, `mediacodec`의 타입 전이), `hal_codec2_client`가 쓰게 하며 `mlstrustedobject`로 둔다.
- `sensors.cil`: `hal_sensors_server`가 system_server와 앱의 memfd를 쓰게 한다.
- `dsa-codec2`: 저장소가 플랫폼 저장소와 같은 `ion-usage`, `dmabuf-usage`를 선언하고 답한다(`system` 힙, 플래그 없음). 게스트 커널의 DMA-BUF 힙은 `system` 하나다.
- 시험: `check-image.py`가 공유 규칙과 `mlstrustedobject` 타입을 확인한다(`make-image.py`의 `MEMFD_SHARING`, `MEMFD_SHARING_SENSORS`). 이미지 워크플로는 보통 앱인 미디어 프로브(`dsa/guest/media-probe/`)를 SDK 도구로 빌드하고, 부팅한 이미지에서 SELinux enforcing으로 실행한다(`dsa/host/platform/linux/tests/media.rs`). 스트리밍 트랙과 정적 트랙이 1초 음을 받아 재생해야 하고, 1초의 H.264와 AAC를 인코딩해 게스트가 나열한 모든 디코더로 디코딩해야 하며, 게스트 로그에 미디어 서비스의 공유 메모리 거절이 없어야 한다.

### 대가와 남은 것
- `mlstrustedobject`는 그 타입의 파일에 대해 앱 사이의 MLS 분리를 푼다. 이 타입들의 파일은 서비스가 만들어 binder로 건넨 memfd뿐이고, 경로로 열 수 없으며, 받을 수 있는 쪽은 여전히 타입 규칙이 정한다. `system_server_tmpfs`와 같은 처지다.
- 전원 HAL(ADPF)과 ContextHub HAL이 앱에 주는 memfd도 Android 17은 `memfd_file`로 허락한다. DSA의 그 HAL들에는 tmpfs 타입이 없어 이번에 다루지 않았다. 앱이 그 큐를 받지 못하면 그 기능만 binder로 물러나는지 확인해야 한다.
- 시험은 게스트가 재생한 위치까지 확인하고, 호스트가 프레임을 받았는지는 확인하지 않는다. 호스트의 오디오 포트는 스트림이 닫힐 때에만 받은 프레임 수를 적는다.

### 확인하지 못한 것
- 이 PC에서는 이미지, 정책(secilc), dsa-codec2, 미디어 프로브를 빌드하지 않았다. Android 17 입력의 `plat_sepolicy.cil`은 받아 두지 않아, 새 규칙이 Android 17의 neverallow에 걸리지 않는지는 Android 16 정책으로만 확인했다. develop의 이미지 워크플로가 처음 확인한다.
- `media.swcodec`의 `querySupportedValues -- transaction failed`와 binder의 `-22`(없는 핸들로의 호출)는 소스로 원인을 찾지 못했다. 앱 쪽 실패와는 따로 일어난다(그 실패가 있으면 media.swcodec은 매퍼 없이 기본 힙을 쓴다). 수정한 이미지의 로그로 다시 본다.
- 신고자의 이미지(KernelSU, LiteGapps)에서의 결과와, 호스트의 GPU 디코더(`c2.dsa.avc.decoder`)로의 디코딩. CI의 호스트는 GPU 디코더를 내놓지 않을 수 있다.

## R26. v0.2.1에서 메모리가 늘고 안드로이드가 느려진 까닭 (NFR-1, NFR-2, NFR-3)

**기준.** 소유자 PC(Windows 11 Pro 26300, x64, Intel Arc, 32 GiB, 호스트 가용 메모리 2.4-3.2 GiB로 "short" 상태가 잦다), Android 17 이미지, v0.1.9부터 v0.2.1까지 같은 PC의 로그를 읽었다. 이 조사에서 빌드하거나 실행하지 않았고, 설치된 DSA와 바탕 화면은 건드리지 않았다. 자료는 `%LOCALAPPDATA%\DSA\logs\dsa-wm.log`(렌더러의 메모리 줄), `C:\ProgramData\DSA\logs\dsa-hostd.log`(서비스의 `memory:` 줄), 사용자별 안드로이드 로그(`dsa-channeld`의 회수 줄과 init의 명령 시간)다. CI의 Image test와 Installer test는 실제 메모리를 재지 않는다. Installer test에는 부팅한 안드로이드가 없어 게스트 값이 없고, 설정 앱 사진의 메모리 값은 가짜(`memory-fixture.ps1`)다. 그래서 v0.1.10과의 비교는 이 로그로만 한다.

**소유자가 잰 값 (v0.2.1, Google Play 설치, 앱 한두 개, 최근 ARM 앱).** 호스트 2446 MiB: vm 상주 1742/private 1787, 렌더러(dsa-gfx) 598/814, 창 관리자 35, 앱 창 71. 게스트 2975 MiB 중 1655 사용: 페이지 캐시 741, 앱 메모리 476, 커널과 나머지 403. "VM이 안드로이드가 쓰는 것 밖에 잡은 몫 0 MiB"이므로 빈 페이지 보고는 제대로 돈다. 문제는 게스트가 쓰는 양 자체다.

### 로그로 본 비교

| 시점 | 호스트 합 | vm | 렌더러 | 게스트 사용 | 캐시 | 앱 | PSS |
|---|---|---|---|---|---|---|---|
| v0.1.9, 앱 창 1개 | 1249 | 923 | 223 | 862 | 277 | 230 | 278 |
| v0.2.1, Google 앱 없음, 창 0개, 부팅 직후 | 877-944 | 744-806 | 102-104 | 820-826 | 170-289 | 217-233 | 270-291 |
| v0.2.1, Google 앱 있음, 창 0개, 부팅 직후 | 980-1218 | 849-977 | 103-217 | 1387-1838 | 460-936 | 348-399 | 685-702 |
| v0.2.1, Google 앱 있음, 창 1개(YouTube) | 1677-2347 | 987-1578 | 386-793 | 1028-1496 | 239-498 | 293-569 | 703-930 |
| v0.2.1, Google 앱 있음, YouTube를 닫고 1-2분 | 777-1019 | 688-932 | 61-62 | 653-975 | 137-325 | 89-182 | 329-338 |

렌더러의 GPU 할당(`dsa-wm.log`의 "GPU-only"): v0.1.9는 앱을 연 동안 66-111 MiB(3-13개, 가장 큰 것 33 MiB), v0.2.1의 YouTube 세션은 567-931 MiB(44-99개, 가장 큰 것 33 MiB)다. 이 수는 렌더러 자신의 장치로 만든 것, 곧 gralloc 버퍼 뒤의 ColorBuffer와 창의 텍스처만 센다(게스트가 디코더 스트림으로 만든 할당은 다른 디스패치를 거쳐 세지 않는다). 창을 닫자 렌더러는 61 MiB로 돌아왔다. 버퍼가 풀리지 않는 누수는 보이지 않는다. 앱이 연 동안의 ColorBuffer(동영상 디코더의 출력 버퍼, 앱의 BufferQueue, 태스크마다 디스플레이 크기의 합성 대상 둘)가 크다.

### 원인별로 나눈 것

1. **DSA의 회귀: 프레임마다 앱의 GPU 메모리 전체를 호스트에서 다시 읽었다 (v0.2.1에서 새로 생김).** guest/mesa 0005(`94262816`, v0.2.0에는 없다)는 게스트가 사본을 두는 호스트 가시 메모리를 coherent로 알리고, 펜스의 첫 성공, `vkWaitSemaphores`, `vkDeviceWaitIdle`마다 그 장치의 모든 사본을 `vkInvalidateMappedMemoryRanges`로 통째로 다시 읽는다. 이 호스트에서 게스트가 보는 메모리 형식은 하나(DEVICE_LOCAL, HOST_VISIBLE, HOST_CACHED)뿐이어서 이미지 메모리까지 모두 사본이 있고, Skia는 프레임마다 펜스를 확인한다. 그래서 앱과 SurfaceFlinger는 프레임마다 자기 GPU 메모리 전체(수십에서 수백 MiB)가 Hyper-V 소켓을 건너오기를 기다렸다. 제출마다 전체 사본의 해시도 다시 계산했다. 측정은 없지만, 코드로 보면 "느려졌다"는 체감의 가장 큰 후보다.
2. **DSA의 기존 비용: 사본을 0으로 채워 만들었다 (patches/0003부터, v0.1.10에도 있다).** 할당마다 `aligned_alloc` 뒤 `memset`으로 사본 전체가 바로 상주했다. 앱의 텍스처, 글리프 아틀라스, 렌더 타깃이 게스트의 앱 메모리(익명)로 한 번 더 잡혔다. CPU가 읽지 않는 메모리다.
3. **Google 앱이 더하는 것.** 같은 v0.2.1에서 창이 없을 때 Google 앱이 있으면 게스트 사용이 약 +560-1010 MiB, PSS가 약 +400 MiB, 캐시가 약 +290-650 MiB다(부팅 직후 1-3분). 앱을 닫고 시간이 지나면 PSS는 약 330 MiB로 내려오지만, Google 앱이 없을 때(270-291)보다 여전히 크다. 게스트의 회수 줄로 보면, 창이 없는 동안에도 내려놓은 캐시가 10-60초 안에 200-440 MiB로 다시 찬다. 그래서 유휴 회수(zram 4단계, `drop_caches`, 압축)가 10-60초마다 되풀이된다. 한 번에 커널 시간 약 0.5-2초다(init 로그의 명령 시간 합). 로그만으로는 무엇이 읽는지 가를 수 없다. Play 스토어와 Play 서비스의 부팅 뒤 작업(업데이트, 동기화)이거나, 내려놓은 캐시를 실행 중인 프로세스가 곧바로 다시 읽는 것이다. 후자라면 정책 쪽(아래 선택지 3)의 문제다.
4. **해상도(밀도).** v0.2.1은 안드로이드를 주 모니터의 밀도로 시작한다(`9b7c92e2`). 그 전에도 태스크는 창이 열리자마자 그 모니터의 밀도를 받았으므로(그때 앱이 다시 시작됐다), 앱이 안정된 뒤의 버퍼 크기는 같다. 버퍼는 창의 물리 픽셀 크기다. 밀도 자체가 버퍼를 6배로 키우지는 않는다. 다만 250% 모니터의 큰 창은 원래 픽셀이 많다. 2560x1536 창의 버퍼 하나가 15 MiB, 태스크의 합성 대상(2880x2880)이 32 MiB다.
5. **화면 캡처의 읽어 오기(guest/mesa 0002, 0006).** CPU가 읽는 버퍼(screencap, ImageReader, SurfaceFlinger의 캡처)에만 붙는다. 앱의 창 버퍼와 합성에는 붙지 않는다. 태스크 스냅숏(창을 숨기거나 닫을 때 시스템이 찍는다)도 SurfaceFlinger 캡처라서 한 장마다 한 번 읽어 오고 그 전에 장치가 쉴 때까지 기다린다. 전환 때의 끊김 후보이지만 상주 메모리는 늘리지 않는다.
6. **페이지 캐시는 Active에서도 줄인다.** 의심과 달리 Dozing에서만 돌려주는 것이 아니다. YouTube 세션 31분 동안 작업 집합 다듬기가 81번(한 번에 66-132 MiB, 목표 256-320 MiB) 돌았다. 측정 순간의 741 MiB는 다듬기 사이에 다시 찬 캐시와 공유 메모리(다듬을 수 없다)를 함께 센 값이다.
7. **VM 크기.** 그 세션들 가운데 한 번은 VM이 3072에서 4608 MiB로 커졌고, 줄이는 요청이 `HcsModifyComputeSystem` 0x800705b4(시간 초과)로 실패해 그 뒤로는 키우지도 줄이지도 않았다. 게스트의 MemTotal은 4383 MiB로 남았다. 이 실패의 원인은 확인하지 못했다.
8. **ARM 번역기.** 기본 번역기 이미지는 부팅마다 loop로 붙지만, ARM 앱이 돌 때에만 그 라이브러리가 캐시에 오른다. 로그로 따로 떼어 볼 수 있는 숫자가 없다.

### 고친 것

guest/mesa 0007(`dsa_shadow_memory.h`): 사본은 커널이 처음 쓸 때에야 내주는 0 페이지(익명 mmap)로 만들고, 앱이 매핑한 할당만 호스트와 맞춘다. 처음 매핑할 때 한 번 다시 읽어 그전에 장치가 쓴 것을 담는다. 앱이 매핑하지 않는 메모리(이미지 등, 앱 GPU 메모리의 대부분)는 보내지도, 다시 읽지도, 건드리지도 않는다. 기대: 프레임마다의 전체 읽어 오기가 매핑된 버퍼(유니폼, 정점, 스테이징, 보통 몇 MiB)로 줄고, GPU를 쓰는 프로세스마다 이미지 메모리만큼의 익명 메모리가 빠진다. 시험: `tests/shadow_memory_test.cpp`(mincore로 상주 페이지를 센다), `test_mapped_memory_patch.py`.

### Google 앱의 비용에 대한 선택지 (4는 구현했고, 3은 먼저 잰다)

1. 그대로 둔다. Google 앱은 사용자의 선택이고, 부팅 직후 PSS 약 +400 MiB, 앱을 닫은 뒤 약 +50 MiB, 캐시 수백 MiB가 그 값이다.
2. Google 앱이 있을 때 캐시 프로세스 상한(지금 8)을 더 낮추거나 Play 서비스의 비상주 프로세스를 제한 대기 버킷에 둔다. 메모리는 줄지만 푸시 알림과 동기화가 늦어질 수 있다.
3. 유휴 회수의 되풀이에 간격 늘리기(되풀이할 때마다 두 배, 앱을 열면 처음으로)를 둔다. 다시 찬 캐시가 대부분 내려놓은 작업 집합이라면 CPU 낭비가 줄고, 그 대가로 다시 찬 메모리가 게스트에 더 오래 머문다. NFR-3(대기 CPU)을 재야 정할 수 있다.
4. Google 앱과 번역기 이미지를 loop 없이 erofs 파일 마운트에 `directio`로 붙인다(`CONFIG_EROFS_FS_BACKED_BY_FILE`). 지금은 loop가 이미지 파일의 캐시와 erofs의 캐시를 겹쳐 두므로 읽은 만큼이 두 번 잡힌다. 겹친 쪽은 차가워서 다듬기가 먼저 거두지만, 부팅 직후의 캐시 몇백 MiB 가운데 일부가 이것이다. 커널 설정과 init 스크립트를 바꾸고 실기에서 Google Play가 그대로 붙는지 확인해야 한다.

소유자는 4를 구현하고, 3은 정책을 바꾸기 전에 먼저 재도록 정했다(2026-11-10).

### 선택지 4: 이미지를 loop 없이 파일에서 바로 붙인다

**확인한 것.** 고정한 커널은 `linux-msft-wsl-6.18.54.1`(6.18.54)이다. 그 원본을 읽었다(GitHub의 `microsoft/WSL2-Linux-Kernel` 태그, 빌드하지 않았다). 파일 기반 erofs(`CONFIG_EROFS_FS_BACKED_BY_FILE`, 6.12부터)가 있고 기본값이 y다. `fs/erofs/super.c`는 블록 장치가 아닌 원본을 `filp_open`으로 열어 그 파일에서 바로 읽고, `directio` 마운트 옵션(6.12부터)을 받아 `/proc/self/mountinfo`에 `,directio`로 보인다. `fs/erofs/fileio.c`는 읽을 때마다 파일을 연 쪽의 자격(`override_creds(file->f_cred)`, 여기서는 init)으로 `vfs_iocb_iter_read`를 부르고, `directio`이고 아래 파일이 `FMODE_CAN_ODIRECT`일 때만 `IOCB_DIRECT`를 붙인다. 쌓인 파일 시스템 위의 파일이나 파일 기반 erofs 위의 파일은 거절하지만, 블록 장치 위 erofs(`/system`)의 파일은 받는다. 스택 깊이는 늘리지 않으므로 그 위에 overlay를 놓아도 깊이 한도(2)에 닿지 않는다.

**바꾼 것.** 커널 설정에 `CONFIG_EROFS_FS_BACKED_BY_FILE=y`를 적었다(loop 드라이버는 apexd가 쓰므로 남긴다). `dsa-gapps.rc`와 `dsa-arm-translation.rc`의 세 마운트는 `loop@` 없이 이미지 파일을 원본으로 하고, 커널에 넘기는 마지막 인자를 `directio,fscontext=...,context=...`로 했다. SELinux 정책에서는 쓰지 않게 된 init의 loop 장치 규칙을 뺐다. init이 이미지 파일을 읽는 규칙(`vendor_data_file`, `system_file`)과 슈퍼블록 형식, 파일 라벨, bind와 overlay는 그대로다. 시험: `test_android_config.py`의 `test_nfr2_fr25_fr32_the_images_are_mounted_from_their_files_without_a_loop_device`(설정, 고정 커널이 6.12 이상인지, 스크립트에 `loop@`가 없고 `directio`가 있는지), 이미지 부팅 확인 "Lay the ARM translator and Google Play over the booted system"은 두 부팅 모두에서 각 이미지의 마운트가 loop 장치(주 번호 7, `/dev/block/loop*`)가 아니고 원본이 이미지 파일이며 `directio`인지 본다(`overlays.rs`의 `file_backed_problems`).

**기대하는 절감.** loop일 때는 이미지에서 읽은 쪽마다 erofs의 캐시와 이미지 파일(ext4)의 캐시에 한 벌씩 있었고, erofs의 메타데이터는 loop 장치의 블록 캐시에 한 벌 더 있었다. 파일 기반이면 메타데이터는 이미지 파일의 캐시에만 있고(몇 MiB), `directio`가 실제로 걸리면 데이터의 두 번째 벌이 없어진다. 부팅 직후 Google 앱이 더하는 캐시 290-650 MiB 가운데 erofs 쪽과 같은 크기의 두 번째 벌, 많게는 그 절반(약 150-300 MiB, 추정)이다. 다만 `directio`가 걸리는지는 아래 파일 시스템이 정한다.

- Google 앱 이미지(`/data/vendor/dsa/gapps/system.img`)는 `/data`의 ext4 위에 있고, `/data`는 파일 단위 암호화(`fileencryption=aes-256-xts:aes-256-hctr2`)에 `inlinecrypt`가 없다. 6.18의 ext4는 인라인 암호화가 아닌 암호화 파일에 직접 I/O를 주지 않고(`ext4_dio_alignment`, `fscrypt_dio_supported`) 보통의 캐시 읽기로 돌린다. 그래서 지금의 이미지에서는 Google 앱의 두 번째 벌이 그대로 남고, 줄어드는 것은 메타데이터와 loop 장치뿐이다. 실패는 아니다. 읽기는 예전처럼 캐시를 거친다.
- 사용자가 설치한 번역기(`/data/vendor/dsa/arm-translation/system.img`)도 같다.
- 기본 번역기(`/system/etc/dsa/arm-translation/default.img`)는 `/system`의 erofs 위에 있다. erofs는 압축하지 않은 파일에만 직접 I/O를 준다. 이미지의 `/system`이 그 파일을 압축해 담았는지는 확인하지 못했다. 압축하지 않았다면 ARM 앱이 도는 동안 번역기의 두 번째 벌이 없어진다.

Google 앱에서 절감을 실제로 얻는 길은 둘이다. 소유자가 정할 일이라 하지 않았다. (가) `/data`를 `inlinecrypt`로 붙이고 커널에 `CONFIG_BLK_INLINE_ENCRYPTION`, `CONFIG_BLK_INLINE_ENCRYPTION_FALLBACK`, `CONFIG_FS_ENCRYPTION_INLINE_CRYPT`를 넣는다. 정책 플래그가 같으면 디스크 형식은 같지만 `/data`의 모든 읽기와 쓰기가 블록 계층의 소프트웨어 암호화로 바뀐다. 쓰기마다 바운스 페이지가 들고 성능은 재 봐야 한다. (나) Google 앱 이미지를 암호화하지 않는 곳(호스트가 붙이는 읽기 전용 디스크 등)에 둔다. 서비스, dsa-channeld, 이미지의 위치가 함께 바뀐다.

### 선택지 3을 정하기 위한 측정

이미지 부팅 확인에 "Measure the idle reclaim with Google Play on the booted image"를 더했다(`overlays.rs`의 `nfr3_the_idle_reclaim_with_google_apps_is_measured_on_the_booted_image`, `tests/idle_reclaim`). 측정이므로 잴 수 없을 때만 실패한다.

- 조건: 게스트 4096 MiB, 프로세서 2개, 네트워크 없음, 앱 창 없음. Google 앱은 LiteGapps가 게스트의 API 수준에 내는 최신 Core 빌드를 확인이 미러로 내려받아 설치한다(사용자가 받는 빌드). LiteGapps에 닿지 못하면 확인용의 작은 빌드로 재고 경고를 남긴다. 그 빌드에는 도는 Play 서비스가 없으므로 그때의 숫자는 이미지를 붙인 시스템의 숫자일 뿐이다. 네트워크가 없으므로 Play 스토어의 업데이트와 동기화는 일어나지 않는다. 소유자 PC의 값과는 그만큼 다르다.
- 방법: Android가 Google 앱과 함께 다시 시작한 뒤 300초 동안 게스트 안의 셸 스크립트가 1초마다 본다. 셸 내장 명령으로만 읽으므로 한 번 보는 데 `sleep` 말고는 프로세스를 만들지 않는다. 보는 것은 `/proc/stat`, init과 그 subcontext(벤더 스크립트의 `write`를 실행한다)와 kswapd0, kcompactd0의 `/proc/<pid>/stat` 시간, `/proc/vmstat`의 `workingset_refault_file`, `pgpgin`, `pswpin`, `pswpout`, `pgmajfault`, `compact_stall`, `/proc/meminfo`의 `Cached` 등이다. 회수의 커널 일은 쓰는 프로세스 안에서 일어나므로, init이 한 번 볼 때 30 ms 이상 커널 시간을 쓴 구간을 회수 한 번으로 센다. 종류는 게스트 로그(`logcat -v monotonic`)의 dsa-channeld 줄로, 없으면 zram으로 내보낸 페이지가 있었는지로 가른다. 단계별 시간(zram, `drop_caches`, 압축, 다듬기)은 init이 50 ms 이상 걸린 명령에 남기는 줄에서 읽는다.
- 무엇이 캐시를 다시 채우는지: 10초마다 모든 프로세스의 major fault(매핑으로 읽어 들인 파일 페이지: APK, dex, 라이브러리)와 각 최상위 cgroup의 `workingset_refault_file`을 읽어, 회수 사이의 틈마다 늘어난 만큼을 프로세스별로 모은다. user 빌드에서 셸은 자기 프로세스의 `/proc/<pid>/io`만 읽을 수 있어서 `read_bytes`는 대부분 비어 있다. `read()`로 읽는 것은 major fault에 잡히지 않는다.
- 결과: 작업 요약과 아티팩트 `idle-reclaim-measurement`(`idle-reclaim.md`, `idle-reclaim.json`, 원자료 `idle-reclaim-samples.txt`, `idle-reclaim-log.txt`). 회수마다 시각, 종류, 앞 회수와의 간격, init의 커널 시간, 단계별 시간, 앞 회수 이후의 refault와 `pgpgin`, 전후의 캐시, zram으로 간 양을 적고, 전체로는 횟수, 평균 간격, 커널 시간 합, kswapd와 kcompactd의 시간, 게스트 CPU 합(한 프로세서의 몇 %인지)과 그 가운데 측정 스크립트 몫을 적는다.
- 해석할 때: `pgpgin`은 블록 장치에서 읽은 양이다. loop일 때는 같은 읽기가 loop 장치와 `/data`에서 두 번 세였지만, 파일 기반 erofs는 bio를 내지 않으므로 이제 한 번만 센다. v0.2.1 로그와 견줄 때 그만큼 줄어 보인다. 아직 CI의 값은 없다. 첫 develop 실행이 남긴다.

### Play 서비스의 데스크톱에 쓸모없는 상주 구성 요소를 끈다 (FR-32)

**조사.** 소유자 PC의 게스트(Android 17, API 37, Play 서비스 26.43.30, 업데이트된 시스템 앱, 부팅 뒤 71분, 창 없음)에서 읽기만 했다: `dumpsys activity services com.google.android.gms`, `dumpsys package com.google.android.gms`, `dumpsys notification`, `dumpsys location`, `dumpsys meminfo -s com.google.android.gms`, `ps -A`. 상태를 바꾸는 명령은 쓰지 않았다.

- Play 서비스 프로세스는 `com.google.android.gms`와 `com.google.android.gms.unstable` 둘이다. 예전의 `.persistent` 프로세스는 이 버전에서 주 프로세스에 합쳐져 따로 없다. 주 프로세스: RSS 36 MiB, TOTAL PSS 81 MiB 가운데 zram에 나간 몫 71 MiB, AppContexts 387개(Chimera 모듈마다 컨텍스트가 하나씩 있다).
- 돌고 있는 서비스는 31개다. 그 가운데 시스템이 묶은 것(위치 제공자, 지오코더, GNSS 보조, 활동 인식 제공자, Trust의 장소 제공자)과 Play 서비스가 부팅 때 스스로 시작해 계속 두는 것(`startRequested=true`)이 있다. 여러 API는 공용 중개 서비스(`chimera.PersistentApiService`, `PersistentApiServiceNoInstantApps`, `PersistentInternalBoundBrokerService`) 하나에 `chimera-action:` 바인딩으로 들어 있다. 이것들은 구성 요소 하나로 끌 수 없고, 끄면 푸시와 계정까지 멈춘다.
- Play 서비스는 자기 구성 요소를 스스로 켜고 끈다. `enabledComponents`에 `thunderbird.EmergencyPersistentService`, `motionsicknessassist.service.MotionSicknessAssistService` 같은 이름이 명시적으로 켜져 있고, `disabledComponents`에도 Play 서비스가 직접 끈 것(`droidguard.DroidGuardPersistentService` 등)이 있다. 모듈이 내려받히거나 서버 플래그(Phenotype)가 바뀌면 이 상태를 다시 쓴다. 그래서 한 번 끄는 것으로는 남지 않는다.

**끄는 것.** 모두 Play 서비스의 주 프로세스에서 도는 서비스다. 프로세스를 끝내지 않고(`DONT_KILL_APP`) 끄면 활동 관리자가 그 서비스만 내린다.

| 구성 요소 | 하는 일 | 데스크톱에서 끄는 이유 |
|---|---|---|
| `crisisalerts.init.CrisisAlertsPersistentService` | 위치 기반 재난 알림 | 들고 다니는 휴대폰을 위한 기능이다. PC는 한곳에 있고, 재난 알림은 사용자의 휴대폰이 받는다 |
| `thunderbird.EmergencyPersistentService`, `thunderbird.EmergencyLocationService` | 긴급 전화·문자 때 위치 전송(ELS) | 게스트에 전화와 문자가 없다 |
| `motionsicknessassist.persistent.MotionSicknessAssistPersistentService`, `.service.MotionSicknessAssistService`, `.service.MotionAssistSysUiService`, `.settings.MotionSicknessAssistTileService` | 차 안에서의 멀미 방지 표시 | 차 안의 휴대폰을 위한 기능이다. 표시할 SystemUI(빠른 설정 타일)도 없다 |
| `nearby.presence.service.LifeCycleService` | 근처 기기 존재 알림(BLE) | 게스트에 블루투스가 없다(`pm list features`에 없다). 앱이 쓰는 Nearby Connections는 공용 중개 서비스에 있어 그대로다 |
| `cast.devicesuggestions.SuggestionsProviderChimeraService` | 출력 전환기의 Cast 기기 추천 | SystemUI의 출력 전환기가 없다. 앱의 Cast API는 그대로다 |
| `remotegestures.api.RemoteGesturesService` | 시계의 제스처로 폰 조작 | 짝지은 시계가 없다 |
| `com.google.android.location.internal.server.HardwareArProviderService` | 센서 허브의 하드웨어 활동 인식을 플랫폼에 잇는 제공자(`ActivityRecognitionProvider`) | 게스트에 하드웨어 활동 인식이 없다. 앱의 활동 인식 API와 위치 제공자는 다른 서비스라 그대로다 |
| `mdm.services.SecureLockService` | 내 기기 찾기의 원격 "기기 잠금" 화면 | 게스트에 잠금 화면(keyguard)이 없고, PC 잠금은 호스트가 한다. 위치 찾기, 소리 내기, 초기화는 다른 서비스(`DeviceManagerApiService`, `RingService`, 기기 관리자 수신기)라 그대로다. 대가: 내 기기 찾기의 원격 잠금이 이 VM을 잠그지 않는다 |
| `dtdi.lifecycle.LifecycleService` | 기기 간 연동(Phone Hub, 다른 기기로 앱 넘기기) | 이 게스트가 데스크톱 자체다. 부팅 완료 방송으로 시작해 계속 남는다 |

**남겨 두는 것과 그 이유.** `gcm.GcmService`와 `gcm.nts.SchedulerService`(푸시, FCM), 공용 중개 서비스 셋(Phenotype, 계정 이벤트, 텔레메트리 등이 함께 들어 있다), 위치 서비스(`FusedLocationService`, `NetworkLocationService`, `GoogleLocationManagerService`, `GoogleLocationService`, `GeocodeService`, `GnssAssistanceService`, `LocationPersistentService`: 앱의 위치), `play.integrity.api.service.IntegrityApiPersistentService`와 `droidguard.DroidGuardService`(Play Integrity), `fido.authenticator.service.AuthenticatorService`(패스키), `auth.setup.devicesignals.LockScreenService`(계정 설정의 기기 신호), `advancedprotection.service.AdvancedProtectionSyncService`(계정 보호), `contextmanager.service.ContextManagerService`(앱이 쓰는 Awareness API), `auth.proximity.firstparty.SystemMemoryCacheService`(CryptAuth 기기 등록과 이어져 있어 계정에 영향이 없다고 확인하지 못했다), `common.stats.GmsCoreStatsService`, `clearcut.debug.ClearcutDebugDumpService`. 백업 전송 서비스는 돌고 있는 목록에 없었다. 시스템의 백업 관리자가 백업할 때 묶으므로 그대로 둔다. Phone Hub의 알림 수신기(`PhoneHubNotificationListenerService`)는 켜져 있지만 알림 수신기로 허용되지 않아 묶여 있지 않으므로 끄지 않았다.

**다시 켜지는 길과 다시 끄는 방법.** 에이전트(`DesktopPlayServices`)가 시작할 때(부팅마다), 그리고 `com.google.android.gms`의 `PACKAGE_ADDED`, `PACKAGE_REPLACED`, `PACKAGE_CHANGED`를 받고 2초 뒤에 상태를 읽어 켜진 것을 한 번의 `setComponentEnabledSettings`로 끄고 로그에 남긴다("turned off Google Play services components a desktop does not use: ..."). Play 서비스가 모듈을 받거나 플래그로 구성 요소를 켜는 일도 패키지 관리자를 거치므로 모두 `PACKAGE_CHANGED`로 온다. 그래서 따로 Phenotype을 막을 필요가 없다. Phenotype 플래그를 밖에서 바꾸는 길은 user 빌드에 없다(플래그 저장소는 Play 서비스의 비공개 데이터이고, 플래그 덮어쓰기 방송은 디버그 빌드에서만 받는다). 시스템 설정의 `component-override`는 매니페스트의 기본값만 바꾸므로 Play 서비스가 명시적으로 켠 구성 요소에는 효과가 없어 쓰지 않았다. Play 서비스가 같은 구성 요소를 한 시간에 다섯 번 넘게 다시 켜면 에이전트는 그 구성 요소를 그 부팅 동안 두고 경고를 남긴다. 끝없이 다투면 CPU를 쓰기 때문이다. Play 서비스의 버전이 구성 요소를 없애거나 이름을 바꾸면 그 이름은 건너뛴다(패키지 관리자는 없는 구성 요소가 섞인 묶음 전체를 거절한다).

**시험.** 에이전트: `gapps/DesktopPlayServicesTest.kt`(`fr32_desktop_irrelevant_play_services_stay_off_after_updates`, 가짜 패키지 관리자). 이미지 부팅 확인: CI의 작은 Google 앱 빌드는 서명되지 않아 Play 서비스가 설치되지 않으므로, Play 서비스 이름으로 이 서비스들과 `GcmService`를 선언한 코드 없는 앱(`dsa/guest/gms-probe`)을 두 번째 부팅 뒤 설치한다. 끌 것이 꺼지고 `GcmService`가 켜져 있는지, 셸에서 다시 켜고 자기 위에 다시 설치(업데이트 방송)한 뒤 다시 꺼지는지 본다(`overlays.rs`의 `play_services_problems`).

**절감.** 재지 않았다. 이 조사는 게스트의 상태를 바꾸지 않았고, 끄는 것은 프로세스를 없애지 않는다. 그래서 기대하는 몫은 Play 서비스 주 프로세스 안의 그 서비스들의 모듈 코드와 힙, 그리고 그것들이 부팅 뒤 계속 하는 일(재난 알림과 ELS의 위치 요청, 근처 기기 탐색, 기기 간 연동의 상태 유지)이다. 어림으로 주 프로세스 PSS의 수 MiB에서 20 MiB 안쪽과, 깨어남과 부팅 직후 CPU가 줄어든다. 위의 "선택지 3을 정하기 위한 측정"은 실제 LiteGapps 빌드를 쓰므로 이 변경 뒤로는 이 서비스들을 끈 상태로 잰다. 확인: 소유자 PC에서 이 변경 앞뒤로 같은 조건(Google Play 설치, 창 없음, 부팅 10분 뒤)에서 `dumpsys meminfo -s com.google.android.gms`의 TOTAL PSS와 TOTAL SWAP PSS, `dumpsys activity services com.google.android.gms`의 서비스 수, `dsa memory`의 앱 메모리를 남긴다.

### 확인하지 못한 것

- 0007의 효과 전부. 이 PC에서 빌드하거나 실행하지 않았다. Graphics test와 이미지의 그래픽 부팅 확인(Vulkan CTS 일부)이 먼저 판단하고, PC에서는 같은 조건(Google Play, YouTube 창 하나)으로 `dsa memory`의 앱 메모리와 PSS, `dsa-wm.log`의 렌더러 줄, 그리고 `androidboot.hardware.dsa_input_trace=1`일 때의 `stage=driver.flush` 줄(`scanned_mb_per_submit`)을 앞뒤로 잰다.
- 프레임마다의 다시 읽기가 실제로 몇 MiB였는지. 0005 뒤의 읽어 오기에는 추적 줄이 없다.
- 창이 없을 때 캐시를 다시 채우는 것이 무엇인지. 게스트에서 `/proc/vmstat`의 `workingset_refault_file`과 `pgpgin`을 회수 전후로 함께 남기면 가를 수 있다. 위의 측정이 그것을 남긴다. 그 값은 아직 없다.
- 파일 기반 erofs로 바꾼 뒤 실제로 줄어든 캐시. CI는 SELinux 강제 모드에서 마운트가 되는지와 마운트의 모양만 본다. 소유자 PC에서 Google Play를 둔 채 부팅 직후의 `dsa memory` 캐시 값을 v0.2.1과 견줘야 한다. 기본 번역기가 `/system` 안에 압축되어 있는지도 확인하지 못했다.
- VM을 줄이는 HCS 요청이 시간 초과로 실패한 원인.

### Google Play의 부팅 뒤 되풀이와 앱 이미지 (2026-11-10)

**기준.** 소유자 PC에서 실행 중인 게스트(Android 17 CP2A.260605.016, Play 서비스 26.43.30, Play 스토어 54.0.09)를 adb로 읽기만 했다(`logcat -d`, `dumpsys`, `/proc`, `getprop`). 부팅 65-76분 뒤에 읽었다. Google Play는 그 부팅 18분 전에 설치됐고, 부팅 4분 전에 Play 스토어가 Play 서비스와 자신을 업데이트했다. main 로그 버퍼(256 KiB)에는 부팅 20분 뒤부터만 남아 있어서, 첫 10분은 events와 system 버퍼, 호스트의 사용자별 안드로이드 로그(커널과 init)로 읽었다. ART Service와 프레임워크의 동작은 AOSP main 소스(art `libartservice`, `artd`, frameworks/base `PackageManagerService`, `DexOptHelper`)로 확인했다.

**찾은 것.**

1. RETRY_UPDATE 폭주의 원인은 장치 구성자(device configurator)가 없는 것이다. `dumpsys package`가 "Configurator: none"을 보인다. WRITE_DEVICE_CONFIG, WRITE_ALLOWLISTED_DEVICE_CONFIG, READ_WRITE_SYNC_DISABLED_MODE_CONFIG의 보호 수준은 `signature|verifier|configurator`이고, 구성자는 `config_deviceConfiguratorPackageName`이 정한다. AOSP 기본값은 빈 문자열이고 Google 기기는 `com.google.android.gms`로 둔다. 그래서 Play 서비스의 설치 권한에 WRITE_DEVICE_CONFIG가 없다(Play 스토어는 검증자라서 있다). Phenotype이 받은 플래그를 DeviceConfig에 쓰는 platformconfigurator는 쓰기를 거절당하고 다시 시도한다. `dumpsys alarm`: `*alarm*:com.google.android.gms.platformconfigurator.RETRY_UPDATE` 720번, 실행 시간 합 2.7초. POST_BOOT(부팅 약 2분 뒤)부터 약 10분 동안(마지막은 부팅 약 12분 뒤) 1초에 한 번 남짓이다. Play 서비스의 다른 알람은 8번 이하다. DeviceConfig 자체는 돈다(`cmd device_config list` 3119개, 동기화 끔 없음). 휴대전화에는 없는, DSA 이미지 쪽의 차이다.
2. 함께 본 다른 되풀이.
   - system_server의 `AiSealSystemService`가 `aiseal_internal` 서비스를 1초마다 찾는다(약 1시간에 3599번). 그 서비스를 내는 `aisealhostservice`는 `service.aiseal.enable=1`일 때에만 시작하고, 이미지는 이 속성을 두지 않는다. 되풀이는 부팅 8분 뒤 shell(uid 2000)의 요청과 같은 때 시작했으므로, 조사 중의 `dumpsys`가 첫 연결을 부른 것으로 보인다. Google Play와는 관계가 없다. 고치지 않았다.
   - Play 서비스의 Cast 탐색(`AOSP-MdnsDiscoveryManag`)이 멀티캐스트 `sendto`에서 EPERM을 받는다(76번).
   - 업데이트된 Play 서비스와 Play 스토어(`/data/app`)의 런타임 권한이 `dumpsys package`의 활성 패키지 항목에서 모두 granted=false이고, 숨은 시스템 패키지 항목에만 GRANTED_BY_DEFAULT가 있다. 출력 방식의 차이인지 실제로 기본 권한을 잃은 것인지는 가르지 못했다.
3. 유휴 중 캐시 재충전. 창이 없는 Idle에서 60초 동안 `workingset_refault_file` +37.5k 페이지(146 MiB), `pgpgin` +133 MiB, `pgsteal_file` +116k 페이지(455 MiB)이고, Cached는 625에서 342 MiB로 줄었다. 부팅부터 76분 동안 refault 2.27M 페이지(8.7 GiB), `pgpgin` 37 GiB다. `pgsteal_kswapd`와 `pgsteal_direct`가 0이므로 페이지 캐시를 거두는 것은 모두 dsa-channeld의 회수(10-15초마다 "reclaiming the guest's memory (Idle, 0 tasks in use)")다. 같은 동안(약 2.5분) 프로세스별 major fault(`/proc/<pid>/stat`): YouTube(캐시 프로세스) 7794, Play 서비스 7372, Play 스토어 4399, system_server 1075, ext.services 954. 다시 찬 캐시는 대부분 이 프로세스들이 다시 읽은 코드와 데이터다. RETRY_UPDATE가 멈춘 뒤에도 이어지므로 폭주만의 문제가 아니라 회수 정책 쪽(위 선택지 3)의 문제다. 그 정책은 다른 작업이 맡고 있어 여기서 바꾸지 않았다.
4. 앱 이미지. Play 서비스 base.apk는 `[status=speed-profile] [reason=install-dm]`(Play 스토어 업데이트의 클라우드 프로필)이다. `dumpsys meminfo -d`의 `.App art`: com.google.android.gms Pss 2.9 MiB와 SwapPss 27.8 MiB. com.google.android.gms.unstable은 `.art mmap`(앱 이미지와 부트 이미지의 합) SwapPss 29.5 MiB다. 앱 이미지는 프로세스마다 풀어서 자기 메모리에 올리므로 프로세스 사이에 공유되지 않는다.

**Android 16/17에서 패키지 하나의 앱 이미지를 없애는 방법.**

- ART Service(`Dexopter.getDexoptOptions`): `generateAppImage = isProfileGuidedFilter && !dalvik.vm.appimageformat.isEmpty()`. 이 속성은 컴파일할 때마다 읽는다. artd는 앱 이미지를 만들지 않는 컴파일에서 있던 `.art`를 지운다(`files_to_delete`). `getDexoptNeeded`는 앱 이미지를 보지 않으므로, 앱 이미지 없이 같은 필터로 컴파일된 패키지를 백그라운드 작업이 이 까닭으로 다시 컴파일하지는 않는다(프로필이 충분히 늘면 다시 컴파일하고, 그때 앱 이미지가 다시 생긴다).
- 패키지별 필터 속성은 SystemUI용(`dalvik.vm.systemuicompilerfilter`)뿐이고, 런처는 speed-profile로 고정된다. 그 밖의 패키지별 조정(`ArtManagerLocal.setAdjustCompilerFilterCallback`, `setBatchDexoptStartCallback`)은 system_server 안에서만 쓸 수 있어 services.jar를 고쳐야 한다.
- `pm compile`과 `pm art`는 root와 shell만 부를 수 있고(`ArtShellCommand.enforceRootOrShell`), `IPackageManager.performDexOptMode`는 system, root, shell과 그 패키지의 설치자만 부를 수 있다. 에이전트(uid 10068)는 어느 것도 아니다.
- 플랫폼 정책에 이미 `domain_trans(init, shell_exec, shell)`이 있어서(console 서비스용) init은 정책을 더하지 않고 `seclabel u:r:shell:s0` 서비스를 띄울 수 있다.
- verify로 컴파일하면 앱 이미지는 없지만 AOT 코드도 없다. 코드가 JIT로만 돌면 JIT 코드 캐시가 프로세스마다 생기고(공유되지 않는다) CPU가 더 들며, 백그라운드 작업이 다시 speed-profile로 올린다. 그래서 같은 프로필의 speed-profile을 앱 이미지 없이 다시 만드는 쪽을 골랐다.

**고친 것.**

1. 프레임워크 오버레이(`DsaFrameworkOverlay`)에 `config_deviceConfiguratorPackageName=com.google.android.gms`. Google Play가 없으면 그 패키지가 없으므로 구성자는 전처럼 없다. Google Play가 있으면 다음 부팅의 권한 갱신에서 Play 서비스가 WRITE_DEVICE_CONFIG를 받는다. 시험: `test_nfr2_google_play_services_is_the_device_configurator`, overlays 부팅 확인의 `cmd overlay lookup`.
2. `gapps-compile.sh`와 `dsa-gapps.rc`. Google Play가 켜진 부팅에서 sys.boot_completed 때와, 에이전트가 `vendor.dsa.gapps.compile`을 바꿀 때마다(Play 서비스나 Play 스토어가 설치되거나 업데이트될 때, 화면이 꺼질 때) init이 `dalvik.vm.appimageformat`을 비우고 스크립트를 shell로 돌린다. 스크립트는 base.apk가 profile-guided이고 reason이 cmdline이 아닌 패키지만 `cmd package compile -m speed-profile -p PRIORITY_BACKGROUND -f`로 다시 컴파일한다. 스크립트가 끝나면 init이 형식을 빌드 값으로 되돌린다(post-fs-data에 `vendor.dsa.gapps.appimageformat`에 둔 값, 없으면 lz4). 시험: `GoogleAppsCompileTests`(rc, 속성, 정책, 가짜 `cmd`로 돌린 스크립트), 에이전트의 `GoogleAppsCompileTest`.
3. 부팅 확인. overlays 확인의 Google 앱 부팅에서 구성자 값, 컴파일 서비스가 끝까지 돌고 형식을 lz4로 되돌렸는지, 알람 폭주(부팅부터 60번 이상이고 평균 10초에 한 번보다 잦음, `nfr2_an_alarm_retried_every_second_after_boot_is_a_storm`)를 본다. CI의 Google 앱은 서명 없는 작은 빌드라 실제 Play 서비스가 설치되지 않는다. 그래서 CI는 오버레이 값, 스크립트, 모든 알람의 폭주만 보고, Play 서비스의 RETRY_UPDATE와 다시 컴파일은 실기에서 본다.

**기대하는 절감과 비용 (재지 않은 추정).**

- 앱 이미지: 늘 떠 있는 Play 서비스 두 프로세스에서 `.App art` 약 25-30 MiB씩이 빠진다. 앱 이미지가 없으면 각 프로세스가 쓰는 클래스를 실행하면서 Dalvik 힙에 올리므로 순 절감은 그보다 작다. 클래스를 조금 쓰는 gms.unstable(DroidGuard)은 대부분, 메인 프로세스는 일부로 보아 합쳐 약 25-45 MiB(PSS, zram에 있는 몫 포함)를 기대한다. Play 스토어의 프로세스들(`:background`, `:quick_launch` 등)에서도 각자의 몫이 빠진다(크기는 재지 않았다).
- 비용: Play 서비스나 Play 스토어가 업데이트되면 한 번 다시 dex2oat한다(백그라운드 우선순위, 수십 초에서 몇 분의 CPU). 화면이 꺼질 때마다 `cmd package art dump` 두 번. Play 서비스 프로세스의 시작은 클래스를 적재하는 만큼 느려진다(프로세스마다 수십에서 수백 ms로 추정). 스크립트가 도는 동안 컴파일되는 다른 앱도 앱 이미지 없이 컴파일된다. 이미 떠 있는 프로세스는 다시 시작할 때까지 예전 앱 이미지를 쥐므로 절감은 그 뒤(대개 다음 부팅)부터다.
- 폭주: 부팅 뒤 약 10분 동안의 RETRY_UPDATE 약 720번이 없어지고, 그만큼 Play 서비스 프로세스가 깨지 않는다.

**확인하지 못한 것.**

- 실기의 다음 부팅에서 `dumpsys package`의 "Configurator: com.google.android.gms", Play 서비스의 WRITE_DEVICE_CONFIG granted=true, `dumpsys alarm`의 RETRY_UPDATE 횟수.
- 스크립트가 실제 Play 서비스를 다시 컴파일하는지(`logcat -s DsaGappsCompile`, `pm art dump com.google.android.gms`의 reason=cmdline), 그 시간, 그 뒤 `dumpsys meminfo -d`의 `.App art`. toybox sed가 스크립트의 sed 식을 GNU sed와 같게 다루는지(단위 시험은 GNU sed로 돈다).
- 절감과 시작 시간 비용의 숫자.
- 유휴 refault(위 3)의 정책 쪽 처리, AiSeal의 1초 되풀이(`service.aiseal.enable`을 둘지, 첫 연결을 막을지), mDNS EPERM, 업데이트된 Google 앱의 기본 권한 상태.
- 구성자가 된 Play 서비스는 이제 DeviceConfig에 실제로 쓴다. 그래서 아래 추가 조사의 `activity_manager/max_cached_processes`처럼 에이전트가 정해 두는 플래그를 Google의 값으로 바꿀 수 있고, 에이전트는 그때마다 다시 쓴다. 두 쪽이 얼마나 자주 번갈아 쓰는지는 실기에서 `dumpsys device_config`와 에이전트 로그로 본다.

### 추가 조사 (2026-11-10): Google Play 서비스가 실제로 드는 메모리와 캐시 프로세스 상한

**기준.** 소유자 PC, Android 17 게스트, Google Play 설치, 열린 창 없음, 부팅 뒤 58분. 읽기만 하는 조사였다(`dumpsys meminfo`, `/proc/meminfo`, zram의 `mm_stat`, `settings get global activity_manager_constants`, `dumpsys activity settings`). 빌드하거나 설치하지 않았다.

**잰 것.**

- Google Play 서비스의 PSS 약 140 MiB 가운데 92%가 이미 zram에 있는 SwapPss였다. `com.google.android.gms`는 PSS 81 MiB 중 SwapPss 74.6 MiB, `com.google.android.gms.unstable`은 54 MiB 중 49 MiB. zram 압축비는 3.14였다. 그래서 호스트가 실제로 내는 몫은 약 50 MiB다.
- 안드로이드의 PSS(`Debug.MemoryInfo.getTotalPss`)는 SwapPss를 압축 전 크기로 더한다. DSA의 보고(`dsa memory`, 로컬 API, 세 설정 앱)가 이 값을 그대로 보여 주었으므로 유휴 게스트가 실제 비용의 약 2.7배로 보였다.
- 깨울 때마다(`dumpsys` 한 번에도) gms의 RSS가 30 MiB에서 73 MiB로 돌아왔고, 다음 전역 유휴 회수(`dsa/guest/channeld/src/reclaim.rs`, cgroup `memory.reclaim`)까지 그대로 머물렀다.
- `settings get global activity_manager_constants`는 `max_cached_processes=8`이었지만 `dumpsys activity settings`는 `max_cached_processes=1024`, `CUR_MAX_CACHED_PROCESSES=1024`였다. R8의 32에서 8로 낮춘 상한이 Android 17에서는 적용되지 않았다.

**캐시 프로세스 상한을 읽는 곳 (AOSP `frameworks/base` main, `ActivityManagerConstants.java`).** 적용되는 값은 `CUR_MAX_CACHED_PROCESSES`다. `updateMaxCachedProcesses()`가 DeviceConfig의 `activity_manager` 네임스페이스 `max_cached_processes`를 읽고, 비어 있으면 프레임워크 리소스 `config_customizedMaxCachedProcesses`(기본 1024)를 쓴다. 전역 설정 `activity_manager_constants`의 파서는 이 키를 더 이상 읽지 않는다. `dumpsys`의 `max_cached_processes=` 줄은 상수 `MAX_CACHED_PROCESSES`(1024)로, 상한과 비교만 될 뿐 바뀌지 않는다.

**바꾼 것.**

1. 보고: 프로세스의 비용은 상주분(PSS에서 SwapPss를 뺀 것)과 zram 안의 압축된 몫(SwapPss에 zram이 잰 비율, `mm_stat`의 사용량 나누기 저장량을 곱한 것, 저장량이 없으면 `/proc/meminfo`의 사용 중인 스왑)의 합이다. 비율을 잴 수 없으면 압축 몫은 "알 수 없음"으로 두고, 압축 전 크기로 세지 않는다. 에이전트는 모든 프로세스의 SwapPss 합과 Google Play 서비스(gms, vending, gsf와 Google 앱 이미지가 들여온 시스템 앱) 전체를 따로 보낸다. `dsa memory`, 로컬 API, 세 설정 앱의 메모리 페이지가 Google Play 서비스를 따로 한 줄로 보여 준다.
2. 깨어난 뒤의 회수: `dsa-channeld`가 2초마다 앱 프로세스를 보고, CPU를 쓴 뒤 6초 조용한 프로세스의 사적 익명 영역을 `process_madvise(MADV_PAGEOUT)`로 zram에 보낸다. 포그라운드 앱과 사용자가 보는 프로세스(`oom_score_adj` 100 미만), 태스크 창이 열린 패키지는 건드리지 않는다. 다른 앱은 perceptible(200)부터, Google Play 서비스는 visible(100)부터 대상이다. 한 번에 한 프로세스, 같은 프로세스는 30초에 한 번, 지난번 뒤로 2 MiB 넘게 늘었을 때만 한다. 줄마다 옮긴 양을 로그에 남긴다. init이 `SYS_NICE`와 `SYS_PTRACE`를 주고, 정책이 그 둘을 허용한다.
3. 캐시 프로세스 상한: 프레임워크 오버레이가 `config_customizedMaxCachedProcesses`를 8로 두고(첫 부팅부터), 에이전트가 DeviceConfig `activity_manager/max_cached_processes`를 8로 쓰며 다른 쪽(Google Play 서비스의 플래그 동기화)이 바꾸면 다시 쓴다. 이전 에이전트가 전역 설정에 쓴 값은 지운다. 오버레이 부팅 확인이 두 부팅 모두에서 `dumpsys activity settings`의 `CUR_MAX_CACHED_PROCESSES=8`을 확인한다.

**확인하지 못한 것.**

- 실기에서의 효과. 같은 조건(Google Play, 창 없음, 깨우기 한 번)으로 `dsa memory`의 Google Play 서비스 줄과 channeld의 `paged out` 로그 줄, gms의 RSS를 앞뒤로 재야 한다.
- 플랫폼 정책에는 `sys_ptrace`를 소수 도메인에만 허용하는 neverallow가 있다. 이미지는 `secilc -N`으로 정책을 컴파일하므로 부팅은 막히지 않지만, 호환성 시험(VTS)에서는 걸릴 수 있다.
- Google Play 서비스가 DeviceConfig `activity_manager`를 실제로 바꾸는지, 바꾼다면 얼마나 자주인지.

### v0.2.2로 올린 뒤 유휴 VM 상주가 늘었다는 보고 (2026-11-11)

**보고.** v0.2.1에서 v0.2.2로 올린 뒤(Windows 11 Pro 26300, x64, 32 GiB, Android 17 이미지 -13, Google Play 설치), 창이 없고 안드로이드가 Doze일 때 서비스 로그의 `memory: host` 줄이 v0.2.1은 host 473-562, vm 432-518(게스트 사용 659-756), v0.2.2는 host 806-967, vm 728-893(게스트 사용 647-802)이었다. 게스트가 쓰는 양은 같은데 VM의 호스트 상주(vmmem의 작업 집합)가 게스트 사용 아래로 내려가지 않는다는 것이었다.

**방법.** 빌드하거나 실행하지 않았고, 바탕 화면과 설치된 DSA는 건드리지 않았다. 읽은 것: `C:\ProgramData\DSA\logs\dsa-hostd.log`(두 판의 줄이 함께 있다), 사용자별 안드로이드 로그(v0.2.1의 마지막 부팅 2026-11-09T19:54:12Z, v0.2.2의 부팅 2026-11-11T00:40:20Z), `v0.2.1..v0.2.2`의 코드 차이, 그리고 실행 중인 v0.2.2에서 `dsa memory`, `Get-Process vmmem*`, 성능 카운터, adb로 `/proc/meminfo`, `/proc/vmstat`, `/proc/diskstats`, `dumpsys deviceidle`.

**찾은 것.**

1. 코드에서 vmmem을 다루는 것은 두 판이 같다. VM 문서의 메모리 설정(`AllowOvercommit`, `EnableDeferredCommit`, `EnableColdDiscardHint`, `EnableColdHint`, 작은 백킹 페이지와 64 KiB 폴트 클러스터, `HostingProcessNameSuffix`)과 커널 명령줄(`page_reporting.page_reporting_order=0`, `swiotlb=2048` 등)은 바뀌지 않았다(커널 명령줄은 두 부팅의 줄을 비교했고, 다른 것은 밀도와 `opengles.version`뿐이다). DSA는 어느 판에서도 vmmem의 작업 집합을 직접 줄이지 않는다(`EmptyWorkingSet`은 창 관리자와 렌더러가 자기 자신에게만 부른다). vmmem이 게스트 사용보다 작아지는 것은 Windows가 호스트 메모리가 모자랄 때 차가운 페이지를 작업 집합에서 내리는 것이고(같은 순간 `vmmemWSL`은 private 1737 MiB 중 182 MiB만 상주했다), 그 동작은 두 판에서 다르지 않다.
2. VM 크기 조절(#562, #564)은 이 비교와 관계가 없다. v0.2.2 로그에는 `Android's memory grows`도 `could not be set`도 없고, 게스트의 MemTotal은 처음부터 2975 MiB 그대로다. 부가 기능 디스크(#578)는 읽기 전용 VHD로 붙을 뿐이고, 이 부팅에서는 Google 앱 이미지를 아직 `/data`에서 붙였다(`sdc1` 읽기 0번). 디스크로 옮긴 이미지는 다음 시작부터 쓰인다. GPU CPU 업로드(#591)는 hvsocket으로 복사하므로 게스트 메모리를 호스트에 고정하지 않는다. 깨어난 뒤의 회수(#572)는 상주 익명 메모리를 줄인다(이 부팅 48번, 한 번에 수 MiB에서 57 MiB).
3. 보고한 v0.2.2의 두 값은 첫 부팅 뒤 5-11분, v0.2.1의 값은 같은 VM이 약 29시간(잠자기 여섯 번 포함) 지난 뒤의 것이다. 첫 부팅에는 이미지 갱신, 앱 이미지 없는 GMS 재컴파일, 부가 기능 디스크 준비가 겹쳤다. 같은 단계끼리 견주면 차이가 없다. v0.2.1의 마지막 부팅에서 YouTube 창을 닫은 뒤 처음 일곱 줄(부팅 뒤 약 27-60분)은 vm 508-932, 게스트 607-975, vm에서 게스트 사용을 뺀 값이 -124에서 +35, 평균 약 -45 MiB였다.
4. 로그 한 줄의 vm과 게스트 수치는 같은 순간의 것이 아니다. v0.2.1 줄의 게스트 보고는 64-215초 전 것이 대부분이고(가장 흔한 값 65 s, 212 s), v0.2.2 줄은 1-3초 전 것이다. 게스트 사용은 회수 주기(캐시가 다시 차고 내려놓기를 10-60초마다 되풀이)에 따라 30초 사이에도 100-190 MiB 오르내린다(아래 표). 그래서 v0.2.1의 "vm이 게스트 사용보다 훨씬 작다"는 일부가 오래된 게스트 수치와 지금의 vm을 견준 것이다.
5. 로그의 "working set"과 "trim" 줄은 게스트 쪽 기록이라 서비스 로그가 아니라 사용자별 안드로이드 로그(`android-<SID>.log`)에 있다(`dsa-channeld: trimming N MiB of cold page cache (working set target N MiB)`). 두 판의 서비스 로그 어디에도 그런 줄은 없고, v0.2.2의 안드로이드 로그에는 이 부팅에서만 23번 있다. 부팅 뒤 처음 20분의 게스트 회수 횟수도 비슷하다(v0.2.1 마지막 부팅 compact 79, reclaim 79, trim 56; v0.2.2 compact 56, reclaim 57, trim 23, pageout 48).

**v0.2.2에서 같은 순간에 잰 값 (부팅 뒤 약 32-35분, Play 스토어 창 1개, `dsa memory`는 게스트에 새 보고를 받는다).**

| 시각 (KST) | vm 상주 | vm private | 게스트 사용 | vm - 게스트 |
|---|---|---|---|---|
| 10:12:20 | 651 | 938 | 694 | -43 |
| 10:13:20 | 815 | 946 | 857 | -42 |
| 10:13:50 | 746 | 880 | 787 | -41 |
| 10:14:21 | 625 | 933 | 671 | -46 |
| 10:14:51 | 782 | 920 | 830 | -48 |
| 10:15:21 | 637 | 945 | 680 | -43 |
| 10:15:51 | 655 | 938 | 707 | -52 |

창이 하나 열린 채로도 vm은 같은 순간의 게스트 사용보다 41-52 MiB 작고, private(커밋)보다 130-310 MiB 작다. 곧 Windows는 v0.2.2의 vmmem도 다듬고 있고, 빈 페이지 보고도 돈다(`dsa memory`: "the VM holds 0 MiB beyond what Android uses"). 부팅 뒤 5-11분의 두 줄(vm - 게스트 +91, +81)은 게스트가 아직 부팅의 일을 하고 Windows가 아직 vmmem을 다듬기 전의 값이다. 이 PC의 호스트 가용 메모리는 그동안 2.4-3.9 GiB였다.

**결론.** v0.2.1과 v0.2.2 사이에 호스트가 VM 메모리를 돌려받거나 다듬는 것을 막은 변경은 찾지 못했다. 보고된 차이는 부팅 뒤 경과 시간이 다른 값을 견준 것과, v0.2.1 줄의 게스트 수치가 몇 분 묵은 것에서 온다. 그래서 고칠 코드를 정하지 않았고 코드는 바꾸지 않았다. 고칠 회귀가 없는데 `nfr2_` 시험을 지어 붙이면 아무것도 지키지 않는다.

**확인하지 못한 것.**

- 창을 모두 닫은 v0.2.2를 몇 시간 둔 뒤의 값. v0.2.1의 432-518 MiB와 견줄 수 있는 것은 그 값뿐이다. 창을 닫는 일은 바탕 화면을 건드리는 것이라 이 조사에서 하지 않았다. 같은 조건(창 없음, Doze, 부팅 뒤 수 시간)에서 `dsa memory`를 30초 간격으로 몇 번 읽어 위 표와 같은 꼴로 남겨야 한다.
- 부가 기능 디스크에서 Google 앱 이미지를 붙이는 다음 부팅의 값. 그때는 `directio`가 실제로 걸려 이미지의 두 번째 캐시가 없어질 것으로 기대한다(재지 않았다).
- v0.2.1 줄의 게스트 보고가 왜 1-3분 묵었는지. 에이전트의 5분 주기와 호스트의 요청 경로는 두 판이 같다.

### v0.2.2에서 창 하나를 보이면 약 390 MiB가 느는 까닭 (2026-11-11)

**보고.** v0.2.2(Windows 11, 노트북 2880x1800 250%와 125% 외부 모니터, 렌더러는 Intel Arc 내장 GPU, Android 17, Google Play 설치)에서 Play 스토어 창 하나만 열고, 최소화하면 작업 관리자의 DSA가 약 600 MB, 복원하면 약 1.3 GB였다. 같은 분의 `dsa memory`: 최소화 host 873 MiB(vm 812, 렌더러 38 상주/563 private, 앱 창 6, 창 관리자 17), 게스트 페이지 캐시 359, 익명 154, 커널 410(zram 133). 보일 때 host 1265 MiB(vm 990, 렌더러 224, 앱 창 33), 페이지 캐시 507, zram 157. 창 크기는 963x1501 px이다.

**방법.** 빌드하거나 실행하지 않았고 바탕 화면과 설치된 DSA는 건드리지 않았다. 읽은 것: `dsa-wm.log`의 렌더러 메모리 줄(같은 부팅, 렌더러 pid 11040과 전날 pid 89524), 사용자별 안드로이드 로그, 읽기만 하는 adb로 `dumpsys SurfaceFlinger`, `dumpsys window windows`, `dumpsys gfxinfo`, `dumpsys meminfo`, `/proc/vmstat`(10초 간격 두 번), `logcat -d`의 `dsa-channeld` 줄, 그리고 고정된 Mesa(`224e91e3`)의 gfxstream 게스트 코드에 이 저장소의 패치를 차례로 적용한 사본.

**찾은 것.**

1. 렌더러의 GPU 할당이 줄지 않고 는다(내장 GPU라 이것이 호스트 RAM이다). pid 11040: 00:44 GPU-only 148 MiB/11개, 00:53 208/13, 237/19, 00:54 291/29, 01:36 403/44, 01:39 475/47. 전날 pid 89524는 1731 MiB/248개까지 갔고, 앱 프로세스가 끝날 때만 줄었다(vending이 끝나자 1091에서 867로). 곧 할당은 게스트 프로세스에 묶여 있고 그 프로세스가 살아 있는 동안 풀리지 않는다. 원인: 게스트 Vulkan 드라이버(`GrallocMinigbm`)는 gralloc 버퍼마다 호스트 ColorBuffer를 한 번 열고 그 참조를 `release(AHardwareBuffer*)`에서만 닫는다. 그 경로는 기기 메모리로 들여온 버퍼(`VkImportAndroidHardwareBufferInfoANDROID`)뿐이다. 창의 버퍼는 Android의 스왑체인이 버퍼마다 `VkNativeBufferANDROID`로 VkImage를 만드는 경로로 오고(hwui는 `Skia (OpenGL)`, GLES는 ANGLE, ANGLE의 창 표면이 그 스왑체인이다), 그 이미지를 없애도 아무것도 닫지 않았다. 그래서 창이 가졌던 버퍼(크기를 바꿀 때마다, 최소화 뒤 복원할 때마다 새로 만든다)가 모두 앱 프로세스가 끝날 때까지 호스트에 남았다.
2. 에이전트의 홈 액티비티(`HomeActivity`, 보이지 않는 홈)가 화면 크기 창을 가졌다. SurfaceFlinger의 버퍼 목록에 `VRI[HomeActivity]` 2880x2880 버퍼 두 개(각 32411 KiB)가 있고, DEVICE 층으로 매 프레임 넘어간다(hwcomposer는 어느 태스크에도 들지 않아 호스트로 보내지 않는다). 게스트 gralloc 63 MiB와 호스트 ColorBuffer 63 MiB가 아무도 보지 않는 투명한 창에 쓰였다.
3. SurfaceFlinger의 클라이언트 타깃(`LegacyFramebufferSurface`) 2880x2880 두 개(63 MiB)가 있다. 화면 크기라 줄일 수 없고, 한 번 클라이언트 합성을 하면 SurfaceFlinger가 끝날 때까지 남는다. 지금은 `usesClientComposition=false`다. 이것은 고치지 않았다(아래).
4. 최소화한 태스크도 hwcomposer가 합성 대상 ColorBuffer 두 개(태스크 버퍼 크기, 이 창은 1024x1536으로 각 6 MiB)를 계속 쥐었다. 창은 자기 스왑체인에 마지막 프레임을 갖고 있으므로 호스트에는 다음 프레임 때만 필요하다.
5. 페이지 캐시: 창이 보이는 동안 작업 집합 다듬기가 10-30초마다 72-147 MiB를 내려놓고(목표 256 MiB), 캐시가 곧 다시 찬다(365, 331, 328, 365, 431, 403, 428 MiB). 10초 동안 `pgpgin` +26 MiB, `workingset_refault_file` +16 MiB, 주 폴트 +63이었다. 곧 다듬기가 가져간 것의 약 60%가 20초 안에 `read()`로 되읽혔다. 한 번 보기(5초)에 되읽힘이 8 MiB라 한계 16 MiB에 못 미쳐 목표가 오르지 않았고, 같은 페이지를 되풀이해 내려놓고 읽었다. 부팅 뒤 약 1시간에 `pgpgin`이 41 GiB, 되읽힘이 6.7 GiB였다. 호스트가 "short"라 60초마다 전체 회수(`drop_caches`)도 돌았다. +148 MiB는 이 톱니의 위쪽을 잰 값이다. 무엇이 1 MiB/s로 새로 읽는지는 shell 권한으로 `/proc/<pid>/io`를 읽을 수 없어 가리지 못했다.
6. 앱 창 프로그램 +27 MiB: 스왑체인 버퍼는 공유 텍스처 크기(1024x1536, 6 MiB)로 그리는 동안 3개, 2초 조용하면 2개(`wanted_swapchain_buffers`), 숨기면 놓는다. 3개 18 MiB에 D3D와 DirectComposition 기본 몫을 더하면 맞는다. 바꿀 것을 찾지 못했다.
7. `dsa memory`의 "processes:"와 Google Play 줄이 늘 "0 resident"였다. 에이전트가 프로세스별 스왑을 `getMemoryStat("summary.total-swap")`로 읽었는데, 그것은 `getSummaryTotalSwap()`, 곧 공유 페이지까지 통째로 센 스왑 아웃 양이지 SwapPss가 아니다. 합이 781 MiB로 PSS 합 577 MiB보다 커서 상주분이 0이 되었다(`android.ext.services`는 PSS 35 MiB에 스왑 61 MiB, dumpsys의 TOTAL SWAP PSS는 25.8 MiB).

**바꾼 것.**

1. `dsa/graphics/patches/guest/mesa/0009-*.patch`: 프로세스의 ColorBuffer 참조에 보유자 수를 둔다. 버퍼를 들여온 기기 메모리와 창 버퍼 위에 만들거나 묶은 VkImage가 각각 보유자이고, 마지막 보유자가 사라질 때 `rcCloseColorBuffer`한다. 두 스레드가 같은 버퍼를 동시에 열면 남는 참조 하나를 닫는다. 시험: `dsa/graphics/test_window_buffer_patch.py`(`nfr1_`).
2. `HomeActivity`가 창을 1x1로 둔다(드래그 캐처 창과 같다). 입력 포커스를 받는 일은 그대로다.
3. hwcomposer: 2초 동안 층이 없는 태스크(최소화, 앱이 뒤로 감)는 합성 ColorBuffer 두 개를 놓고, 다음 프레임이 다시 만든다. 그때가 되면 SurfaceFlinger에 프레임을 청한다. 시험: `nfr1_a_task_without_layers_lets_go_of_its_buffers_only_after_a_while`.
4. 작업 집합 다듬기: 다듬기마다 그 뒤 되읽힌 양을 센다. 그것이 다듬은 양의 4분의 1에 이르면 다듬기가 작업 집합을 가져간 것이므로, 바닥을 "남긴 목표 + 되읽힌 양"으로 올린다. 바닥은 아무도 되읽지 않은 다듬기가 한 번 지나갈 때마다 64 MiB씩 내려가고, 앱이 닫히면 256 MiB로 돌아간다. 한 번만 읽힌 파일은 목표 위로 쌓이는 대로 다음 다듬기에 나간다. 시험: `nfr1_a_trim_whose_cache_comes_back_slowly_is_not_taken_again`.
5. 에이전트가 프레임워크의 숨은 `getSummaryTotalSwapPss()`(dumpsys의 TOTAL SWAP PSS)를 부르고, 어떤 프로세스도 PSS보다 많이 스왑 아웃했다고 세지 않는다. 호스트는 옛 에이전트가 보낸 합이 PSS 합보다 크면 그 합 대신 가장 큰 프로세스들의 몫(각각 PSS 이하)을 쓴다. 시험: `nfr2_no_process_counts_more_swapped_out_than_its_pss`(에이전트), `nfr2_a_swap_total_larger_than_the_pss_does_not_make_every_total_zero_resident`(호스트).

**설계상 기대치 (재지 않았다).**

| 항목 | 전 | 후 |
|---|---|---|
| 렌더러 GPU 할당, 창 하나로 1시간 | 148/11에서 475/47로 계속 늚 | 살아 있는 버퍼만큼에서 멈춤: 클라이언트 타깃 63, Play 창 버퍼 4개 23, 합성 타깃 12, ANGLE 내부 몫 |
| 홈 액티비티 버퍼 | 게스트 63 + 호스트 63 MiB | 1x1 두 개 |
| 최소화한 창의 합성 타깃 | 12 MiB | 2초 뒤 0 |
| 보이는 동안 다듬기 | 10-30초마다 72-147 MiB, 그 60% 되읽힘 | 되읽힌 것은 다시 다듬지 않고, 새로 읽힌 것만 나감 |
| `dsa memory` processes 줄 | 0 resident | 상주분이 보임 |

**확인하지 못한 것.**

- 위 모든 수치. 바뀐 게스트 드라이버, 에이전트, hwcomposer, channeld가 담긴 이미지로, 같은 조건(Play 스토어 창 하나, 최소화와 복원, 크기 바꾸기를 여러 번)에서 `dsa-wm.log`의 렌더러 줄이 늘지 않는지, `dumpsys SurfaceFlinger`의 `HomeActivity` 버퍼가 1x1인지, 안드로이드 로그의 `trimming` 줄 간격과 `workingset_refault_file` 증가가 줄었는지를 재야 한다. 렌더러의 할당 수를 자동으로 재는 시험은 실제 GPU와 안드로이드가 있어야 해서 이 변경에 없다.
- 창 버퍼의 참조를 VkImage가 사라질 때 닫는 것과 호스트가 그 이미지의 `vkDestroyImage`를 처리하는 순서. 둘은 다른 스트림이라 닫기가 먼저 닿을 수 있다. 그러면 호스트 이미지가 풀린 메모리에 묶인 채 곧 없어지는데, Vulkan에서는 쓰지 않는 한 허용된다. 다른 프로세스(SurfaceFlinger, hwcomposer)가 아직 쥔 버퍼는 그 참조로 남는다.
- 클라이언트 타깃 63 MiB. 줄이려면 SurfaceFlinger의 `FramebufferSurface`가 클라이언트 합성이 없을 때 버퍼를 놓게 하는 프레임워크 패치가 필요하다. 이 변경에 넣지 않았다.
- 1 MiB/s로 파일을 새로 읽는 프로세스. root 셸이나 `/proc/<pid>/io`를 읽을 권한으로 가려야 한다.

### 유휴 기준선: 커널과 상주 서비스가 잡는 것, 줄인 것 (2026-11-11)

**기준.** 소유자 PC(Windows 11 Pro 26300, x64, 32 GiB), v0.2.2, Android 17 x86_64 이미지(`CP2A.260605.016`, 증분 `16373615.dsa79c0f759bacb`), Google Play 설치, 부팅 뒤 1시간 16분, VM 3072 MiB와 프로세서 4개. 잴 때 Play 스토어 창 하나가 열려 있었고 다른 앱 하나(`skplanet.musicmate`)가 캐시로 남아 있었다. 빌드하거나 실행하지 않았고 바탕 화면은 건드리지 않았다. 읽은 것: `dsa memory`, adb의 shell 사용자로 `dumpsys meminfo`, `/proc/meminfo`, 모든 프로세스의 `/proc/<pid>/status`, `/proc/mounts`, `logcat -d -b kernel`(부팅 때의 커널 메시지), `getprop`, `pm list features`, 이미지의 init 스크립트. user 빌드의 shell은 `/proc/vmallocinfo`, zram의 sysfs 파일, `/sys/kernel/slab/*`의 속성을 읽지 못하고, 이 커널에는 `/proc/slabinfo`가 없다. 그래서 slab과 vmalloc은 합계만 알고 캐시별 내역은 모른다. 이미지의 `su`는 쓰지 않았다(호스트가 바탕 화면에 승인 창을 띄운다).

**잰 것.**

| 항목 | 값 | 출처 |
|---|---|---|
| 호스트 합 | 1074 MiB: vm 상주 749(private 942), 창 관리자 29, 렌더러 260, 앱 창 36 | `dsa memory` |
| 게스트 사용 | 823 / 2975 MiB: 페이지 캐시 214, 앱(익명) 127, 커널과 나머지 456 | `dsa memory` |
| 커널과 나머지 456의 내역 | 회수 못 하는 slab 100, 커널 스택 21, 페이지 테이블 40, vmalloc 60, per-CPU 6, zram 저장소 164, 이름 없는 것 64 | `dsa memory` |
| zram | 압축 전 478 MiB를 164 MiB에 보관(2.91배, LZ4), 크기 1488 MiB | `dsa memory` |
| 부팅 때 커널이 떼어 둔 것 | 97 MiB. 커널 이미지 41 MiB(code 20873K, rwdata 2958K, rodata 14904K, bss 2732K), 3 GiB의 페이지 구조체 48 MiB(786079 페이지 × 64 B), swiotlb 4 MiB, ftrace 레코드 0.9 MiB(59032개, 232 페이지) | 커널 부팅 메시지 `Memory:`, `ftrace:` |
| 스레드 | 1347개(커널 스택 16 KiB씩 = 21 MiB). 커널 스레드 230개: ext4-rsv-conversion 구조 스레드 75개(APEX의 ext4 마운트마다 하나), kverityd 고우선 워커 약 40개, kdmflush 17개. 사용자 스레드 1117개: system_server 252, Play 스토어 113, Play 서비스 86, musicmate 67, Play 스토어 배경 63, 에이전트 39 | `/proc/*/status` |
| 페이지 테이블 | 사용자 프로세스 98개의 VmPTE 합 39.3 MiB. system_server 2.4, Play 서비스 2.0, Play 스토어 2.0. HAL과 네이티브 서비스 32개는 평균 0.19 MiB(스레드 평균 1.7개) | `/proc/*/status` |
| 마운트 | ext4 170개(APEX 약 75개가 loop와 dm-verity 위의 ext4, 각각 두 번), erofs 18개, overlay 14개 | `/proc/mounts` |
| DMA-BUF | 230 MiB(거의 모두 매핑되지 않음), Play 스토어 창이 열린 동안 | `dumpsys meminfo` |

PSS(`dumpsys meminfo`, zram에 있는 몫을 압축 전 크기로 센다): Play 스토어 178(창이 열림), system_server 131, Play 서비스 73, musicmate 47, 에이전트 32, android.ext.services 30, Play 스토어 배경 28, Play 서비스 unstable 18, MediaProvider 15, SurfaceFlinger 14, NetworkStack 12, 설정 11, partnersetup 10, phone 8.5, audioserver 7.0, webview_zygote 6.9, media.swcodec 6.4, zygote64 6.0 MiB. 그 밖의 네이티브 서비스와 HAL 약 70개가 각각 0.6-4 MiB다. `dsa memory`가 세는 실제 비용(상주와 zram 몫)으로는 system_server 76(상주 39, zram 37), Play 서비스 27, 에이전트 12 MiB다.

**HAL 프로세스 하나의 비용.** PSS 0.77-1.4 MiB(잰 값), 페이지 테이블 약 0.19 MiB, 스레드 1-3개의 커널 스택 16-48 KiB, 그리고 task, mm, VMA, binder 객체의 slab(재지 못했다, 수백 KiB로 본다). 하나에 약 1.2-1.8 MiB다.

**바꾼 것과 기대하는 절감.**

1. 하드웨어가 없는 예제 HAL 13개(APEX: authsecret, rebootescrow, cas, contexthub, input.processor, ir, memtrack, net.nlinterceptor, tetheroffload, neuralnetworks의 샘플 드라이버 셋, secure_element, usb, vibrator)와 가짜 얼굴·지문 HAL 둘(평범한 vendor 파일)을 이미지에서 뺐다. 얼굴, 지문, 적외선, 컨텍스트 허브 기능도 `unavailable-features.xml`로 거뒀다. 기능이 남아 있으면 system_server가 생체 인증 서비스와 컨텍스트 허브 서비스를 시작해 HAL을 기다리고, 적외선 서비스는 기능이 있는데 HAL이 없으면 시작을 거부해 system_server가 죽는다. 이 17개 프로세스의 PSS 합은 16.3 MiB였다(얼굴 1.2, 지문 0.85, NNAPI 샘플 셋 4.0, 나머지 0.77-1.13씩). 페이지 테이블 약 3.3 MiB, 커널 스택 약 0.5 MiB, slab 약 2-4 MiB를 더해 게스트에서 약 20-24 MiB를 기대한다. PSS의 일부는 이미 zram에 압축되어 있으므로 호스트가 실제로 아끼는 것은 약 15-20 MiB로 본다(재지 않았다). 남긴 것: thermal(게임의 열 여유 API), drm.clearkey(ClearKey 콘텐츠), identity, light, wifi, boot, 보안 HAL들, motioncontext(무엇에 쓰는지 확인하지 못해 남겼다). 커밋 `89590e3a`.
2. zram에 두 번째 압축기로 zstd를 두었다(`CONFIG_ZRAM_MULTI_COMP`, `recomp_algorithm`을 `swapon_all` 전에). 유휴 회수가 차가운 페이지를 zram으로 보낸 뒤 zram의 페이지를 모두 idle로 표시하고, 회수마다 최대 64 MiB(16384 페이지)를 zstd로 다시 압축하고, zram을 압축 정리한다. 스왑마다 쓰는 압축기는 LZ4 그대로라서 앱을 쓰는 동안의 스왑 속도는 바뀌지 않는다. 이미 다시 압축한 페이지는 건너뛰고, 다시 읽힌 페이지는 zram을 떠나므로 차갑게 남는 것만 zstd가 된다. 안드로이드 익명 메모리에서 zstd는 LZ4보다 약 20-30% 더 작게 압축한다고 보고, 164 MiB가 약 125-135 MiB가 되어 약 30-40 MiB를 기대한다(재지 않았다). 비용: zstd의 압축 스트림(프로세서마다, 합쳐 1-2 MiB로 본다), 회수 한 번에 init이 0.3초 안팎 바쁜 것, zstd로 압축된 페이지를 다시 읽을 때 LZ4보다 몇 배 느린 해제(페이지당 수 마이크로초). 커밋 `f2f6b4ac`.
3. config-wsl이 WSL 배포판을 위해 내장하는 것 가운데 게스트가 쓰지 않는 것을 뺐다: XFS, squashfs, ISO 9660, UDF, ext2(ext4가 대신 붙인다), NVMe, RAM 디스크, KSM, kallsyms의 변수 이름(`KALLSYMS_ALL`, 라이브 패치가 함께 빠진다). 커널 이미지는 VM이 도는 내내 상주하므로 그만큼이 모든 게스트에서 준다. 약 3 MiB로 본다(대부분 XFS, 재지 않았다). 남긴 것: BTF(netbpfload가 맵을 BTF와 함께 만든다, 부팅 로그 `btf:1`), ftrace(perfetto와 atrace), vfat, f2fs, erofs. 커밋 `88480b1a`.
4. CI가 릴리스마다 수치를 남긴다. Image test에 boot check를 하나 더 두었다("Measure the memory with Google Play and one app window on the booted image"): LiteGapps의 빌드로 Google Play를 설치하고 다시 부팅한 뒤 설정 창 하나를 열고, 1분 손대지 않은 뒤 `dsa memory`와 같은 방법으로 10초 간격 여섯 번 읽는다. crosvm 프로세스의 상주·private, 창 관리자, 렌더러, 앱 창, 서비스, 게스트의 사용, 커널 항목, zram, 프로세스 비용(상주와 zram 몫), Google Play 서비스의 몫, `dumpsys meminfo`의 프로세스별 PSS를 중앙값으로 job summary와 `memory.json`(artifact `memory-measurement`)에 적는다. 기준선(`dsa/host/platform/linux/tests/memory_check/baseline.json`)보다 4분의 1과 100 MiB를 모두 넘게 늘었을 때만 실패한다. 기준선은 아직 비어 있다: 첫 develop 실행의 `memory.json`의 `baseline` 값을 그 실행과 이미지와 함께 옮겨 적어야 비교가 시작된다. 이 수치는 Linux 러너(KVM 위 crosvm, 렌더러는 lavapipe)의 것이라 Windows의 `vmmem`과 같지 않다. 같은 이미지끼리의 회귀를 잡는 용도다.

**바꾸지 않은 것과 그 이유.**

- VM 시작 크기 3072 MiB. 페이지 구조체가 48 MiB이고 VM이 도는 내내 상주한다. 2048 MiB로 시작하면 16 MiB가 준다. SPEC NFR-2가 시작 크기를 3 GiB로 정하고 있어서 바꾸지 않았다. 소유자에게 제안한다: 비용은 Google Play가 있는 부팅 직후(게스트 사용 1.4-1.8 GiB, 위 R26의 표)에 핫애드가 한두 번 일어나는 것이고, 핫애드된 메모리의 페이지 구조체는 그 메모리 안에 놓이므로(`MHP_MEMMAP_ON_MEMORY`) 시작 크기 밖의 비용은 늘지 않는다.
- zram 크기(메모리의 절반, 1488 MiB). zram의 슬롯 표가 슬롯마다 16 B, 약 6 MiB의 vmalloc이다. 절반으로 줄이면 3 MiB가 주지만 압축해 둘 수 있는 양도 준다.
- zram writeback(디스크로 내보내기). 뒷받침 장치가 있어야 하고, 쓰기는 사용자의 디스크를 닳게 한다. Android 17의 mmd가 writeback과 재압축을 하지만 이 빌드에서는 aconfig 플래그가 꺼져 있어(`mmd.enabled_aconfig`가 없다) `mmd_setup`이 아무것도 하지 않는다. aconfig 플래그를 켜려면 이미지의 플래그 저장소를 바꿔야 한다. 재압축은 위 2로 대신했다.
- ART 힙. 이미 1 GiB 휴대전화의 값이다(`heaptargetutilization` 0.75, `heapminfree` 512k, `heapmaxfree` 8m). 더 낮추면 GC가 잦아지는 데 비해 줄어드는 몫은 프로세스마다 수 MiB 이하다.
- zygote 프리로드. zygote64는 PSS 6 MiB(RSS 19 MiB)이고 그 페이지를 모든 앱이 나눠 쓴다. 프리로드를 줄이면 그 비용이 앱마다 따로 생긴다. Google Play 서비스의 프로세스 다섯과 시스템 앱이 늘 있으므로 지금이 낫다.
- webview_zygote(PSS 6.9 MiB). WebViewUpdateService가 부팅 때 바로 시작한다. 늦게 시작하게 하려면 프레임워크를 고쳐 빌드해야 하고, 그것은 소유자에게 먼저 물어야 한다.
- com.android.phone(PSS 8.5 MiB, 그중 대부분 zram). 영구 프로세스라 system_server가 바로 다시 띄운다. 전화 기능은 이미 거뒀다. 없애려면 프레임워크 변경이 필요하다.
- ext4-rsv-conversion 구조 스레드 75개(약 2 MiB). 읽기 전용 ext4 마운트에도 하나씩 생긴다. 읽기 전용일 때 만들지 않게 하는 커널 패치는 다시 쓰기로 붙일 때를 함께 다뤄야 해서 이번에 하지 않았다.
- swiotlb(4 MiB), KFENCE 풀(끔), dentry·inode·TCP·UDP 해시 표: 이미 커널 명령줄로 줄여 두었다.
- 렌더러의 GPU 메모리, 창을 보일 때 늘어나는 페이지 캐시, 앱 창 프로그램의 버퍼, `dsa memory`의 프로세스 줄은 다른 작업이 맡았다. 위 DMA-BUF 230 MiB도 창이 열린 동안의 버퍼라 그쪽에 속한다.

**확인하지 못한 것.**

- 위 1-3의 절감은 모두 기대값이다. 이 PC에서 빌드하거나 부팅하지 않았다. Image test와 Kernel test가 develop에서 이미지와 커널을 만들고 부팅한다. 특히 SELinux가 enforcing일 때 `vendor_init`이 zram의 sysfs 파일(`recomp_algorithm`, `idle`, `recompress`, `compact`)에 쓸 수 있는지는 부팅 로그의 거부 줄로 확인해야 한다.
- slab 100 MiB와 vmalloc 60 MiB의 캐시별 내역. root로 `/sys/kernel/slab`과 `/proc/vmallocinfo`를 읽어야 한다. VMA(`vm_area_struct`, `maple_node`), SELinux 정책(`avtab_node`), dm-bufio(파티션과 APEX의 dm-verity 해시 블록), binder를 의심한다.
- CI의 첫 측정값과 기준선. 기준선을 적기 전에는 비교하지 않는다.
- 뺀 HAL을 앱이 찾는 경우(진동, NNAPI 가속, IR)에 앱이 하드웨어가 없는 기기처럼 동작하는지. 실기에서 확인해야 한다.

### 소유자가 승인한 네 항목 (2026-11-11)

**기준.** 위 유휴 기준선과 같은 PC와 이미지에서 잰 값을 출발점으로 삼았다. 이 변경에서 빌드하거나 실행하지 않았고, 아래 절감은 모두 기대값이다. 프레임워크 원본은 framework-lock.json이 고정한 커밋(frameworks/native `fcbde2bc`(16), `ae266dcb`(17), frameworks/base `94b4c163`(17), packages/services/Telephony `4a3830d9`(17))에서 읽었다.

1. SurfaceFlinger의 클라이언트 타깃. HWC3에는 클라이언트 타깃 크기를 정하는 API가 없다(`ClientTargetProperty`는 픽셀 형식과 데이터 공간뿐이다). `ro.surface_flinger.max_graphics_width/height`로 줄이면 SurfaceFlinger가 줄인 버퍼에 그리므로, 클라이언트로 합성되는 YUV 영상의 해상도가 떨어진다. 그래서 크기는 그대로 두고 쓰지 않을 때 놓게 했다. frameworks/native 0004(16, 17): 클라이언트 합성이 없는 프레임이 마지막 클라이언트 합성 프레임보다 1초 뒤이면, 그 프레임이 표시된 뒤 `FramebufferSurface`가 현재 버퍼를 큐에 돌려주고 `discardFreeBuffers`로 큐의 버퍼를 모두 해제한다(생산자 쪽 `Surface`도 `onBuffersDiscarded`로 놓는다). `RenderSurface`는 그 버퍼들의 텍스처 캐시를 비운다. 다음 클라이언트 합성 프레임이 새 버퍼를 할당하고 HWC에 통째로 보낸다. hwcomposer는 마지막 클라이언트 합성 2초 뒤 클라이언트 타깃 ColorBuffer의 호스트 참조를 닫고, 그때 SurfaceFlinger에 프레임을 청한다. 그 프레임에서 SurfaceFlinger도 버퍼를 놓는다. 스크린샷과 screencap은 자기 버퍼에 그리므로 영향이 없다. 기대: 클라이언트 합성이 없는 동안 렌더러 GPU 메모리 약 63 MiB(2880x2880 RGBA 두 개). 비용: 영상이 다시 나올 때 첫 프레임에 버퍼 두 개를 할당하는 수 ms. 시험: `nfr1_the_client_target_is_let_go_after_a_while_without_client_composition`(hwcomposer), `test_nfr1_both_versions_free_the_client_target_when_nothing_is_composed_into_it`(패치). 패치는 Framework build를 거쳐야 이미지에 들어간다. 이 변경에서는 두 패치가 고정 커밋의 원본에 그대로 적용되는지(`apply --check`)까지만 확인했다.
2. VM 시작 크기 3072에서 2048 MiB로(`DEFAULT_MEMORY_MB`, Windows, Linux, macOS 공통). 늘리는 규칙은 그대로이고(한 번에 현재 크기의 절반, 최소 1 GiB), 2 GiB에서 처음 늘면 3 GiB가 된다. 기대: 부팅 메모리의 페이지 구조체가 48에서 32 MiB로, 16 MiB 준다. 비용: Google Play가 있으면 부팅 직후 핫애드가 한두 번 일어난다. 시험: `nfr2_the_vm_boots_at_two_gib_and_grows_from_there`, 그리고 Linux와 macOS의 기존 `nfr2_` 시험을 2048에 맞췄다.
3. com.android.phone. TeleService의 `PhoneGlobals.onCreate`는 `FEATURE_TELEPHONY`가 없으면 바로 돌아가고, `TelecomAccountRegistry`도 만들어지지 않는다. 그래서 phone, isub, 통신사 설정 서비스는 지금도 게시되지 않고, system_server는 이미 그것 없이 돈다. TeleService가 없는 Android TV 빌드와 같다. 이미지에서 TeleService를 뺐다(`UNNEEDED_APPS`). Telecom(VoIP 앱이 쓰는 ConnectionService)과 telephony provider(같은 프로세스 이름으로, 앱이 물을 때만 뜬다)는 남긴다. 기대: PSS 8.5 MiB(그중 대부분 zram), 호스트에서 약 3-5 MiB. 시험: `test_nfr1_the_phone_process_is_not_in_the_image`. Framework build는 필요 없다.
4. webview_zygote를 처음 쓸 때 시작하기. 하지 못했다. `WebViewUpdateServiceImpl2`가 provider를 준비한 뒤 `SystemImpl.ensureZygoteStarted()`로 `WebViewZygote.getProcess()`를 바로 부르고, 이를 막는 설정, 시스템 속성, aconfig 플래그가 없다. 부팅 뒤 webview_zygote를 끝내면 system_server가 죽은 소켓을 쥔 채 남아 다음 렌더러 시작이 실패하고, 재부팅 전까지 WebView가 열리지 않는다. 그래서 services.jar를 고쳐야 한다(`ensureZygoteStarted`가 아무것도 하지 않으면, 첫 렌더러 시작 때 `ProcessList`가 zygote를 띄우고 그 뒤로 남는다). 지금 Framework build는 SurfaceFlinger, libhwui, libEGL, KeyMint만 만들고 frameworks/base의 일부만 받으므로 services.jar를 만들지 못한다. 방법은 둘이다. (가) Framework build가 services.jar를 만들고, 이미지가 그것을 시스템 서버 클래스 경로에 맞게 다시 컴파일한다. 받을 트리와 빌드 시간이 크게 는다. (나) make-image.py가 앱의 dex를 고치는 방식(`edit_dex`)으로 services.jar의 그 호출 하나를 지우고 services.jar를 다시 컴파일한다. 시스템 서버 jar를 다시 컴파일하는 경로는 아직 없다. 어느 쪽이든 system_server의 코드를 바꾸므로 소유자가 고른 뒤 한다. 기대: webview_zygote PSS 6.9 MiB(WebView를 쓰기 전까지). 비용: 첫 WebView가 zygote 시작(수백 ms)을 기다린다.

**확인하지 못한 것.** 위 수치 모두. 1은 Framework build로 만든 SurfaceFlinger가 담긴 이미지에서 영상을 틀었다 끄고 2초 넘게 지난 뒤, `dumpsys SurfaceFlinger`의 FramebufferSurface 슬롯이 비고, hwcomposer 로그에 "let go of the client target" 줄이 남고, `dsa-wm.log`의 렌더러 메모리가 약 63 MiB 주는지 봐야 한다. 영상을 다시 틀 때 첫 프레임이 깨지지 않는지도 봐야 한다. 2는 2 GiB 부팅과 Google Play 첫 부팅의 핫애드를 Image test와 실기에서 봐야 한다. 3은 TeleService 없이 부팅해 system_server가 telephony 때문에 죽지 않는지, 설정의 휴대전화 정보 화면이 열리는지를 Image test의 로그로 봐야 한다.

### zram writeback과 빈 페이지 다시 보고 (2026-11-11, v0.2.4)

**목표.** 소유자 PC의 zram 저장소는 압축된 익명 메모리 100-160 MiB를 쥐고 있다(위 기준선: 압축 전 478 MiB를 164 MiB에). NFR-1의 앱 하나 250 MiB에 다가가려면 Doze 동안 차갑게 남는 이 몫을 메모리 밖으로 내보내고, 게스트가 푼 메모리가 더 빨리, 더 작은 조각으로 호스트에 돌아가 VM 상주와 게스트 사용의 차이가 줄어야 한다.

**방법.** 빌드하거나 실행하지 않았고 바탕 화면과 설치된 DSA는 건드리지 않았다. 읽은 것: 고정 커널(`linux-msft-wsl-6.18.54.1`)의 `drivers/block/zram/zram_drv.c`, `Documentation/admin-guide/blockdev/zram.rst`, `mm/page_reporting.c`, `drivers/hv/hv_balloon.c`, AOSP `system/core`의 `fs_mgr/fs_mgr.cpp`(`PrepareZramBackingDevice`, `ShouldSkipZramSetup`)와 `fs_mgr/libfstab/fstab.cpp`, `init/builtins.cpp`, Android 16 target_files의 `plat_sepolicy.cil`, `plat_file_contexts`, `plat_property_contexts`. 내려받은 것은 `.scratch/zram-src/`에 있다.

**찾은 것.**

1. zram writeback은 이 커널에 있다(`CONFIG_ZRAM_WRITEBACK`). 뒷받침 장치는 디스크 크기를 정하기 전에 `backing_dev`에 이름을 써야 하고, 그 뒤 `writeback`에 `huge`, `idle`, `huge_idle`, `incompressible`, `page_index(es)=`를 쓴다(6.16부터 `type=` 꼴도 받는다). `writeback`에는 `recompress`의 `max_pages` 같은 상한이 없다. 상한은 `writeback_limit_enable`과 `writeback_limit`(4 KiB 단위로, 쓸 때마다 줄어 0이면 `-EIO`로 멈춘다)뿐이다. writeback은 페이지를 압축을 풀어 4 KiB 그대로 동기 쓰기 한 번씩으로 쓴다. 그래서 압축된 페이지 하나를 쓰면 메모리는 그 압축 크기(약 1.3 KiB)만큼만 줄고, 압축되지 않은 페이지(`huge`)는 4 KiB가 준다.
2. `idle`에 초 수를 쓰면(`CONFIG_ZRAM_TRACK_ENTRY_ACTIME`) 그보다 오래 쓰이지 않은 페이지만 idle로 표시하고, 6.18의 `mark_idle`은 그보다 젊은 페이지의 표시를 지운다. 그런데 재압축(`recompress_slot`)은 `zram_free_page`를 부르고, 그 함수가 `ac_time`을 0으로 만든다. PR #622가 회수마다 zstd로 다시 압축하므로, 그대로라면 재압축된 페이지는 모두 부팅 뒤 한 번도 쓰이지 않은 것으로 보여 나이와 상관없이 디스크로 나간다. 재압축은 사용이 아니므로 그 시각을 지키는 커널 패치를 두었다.
3. fs_mgr는 fstab의 `zram_backingdev_size=`가 있으면 `swapon_all` 안에서 `/data/per_boot/zram_swap`을 열고(`O_CREAT`), `fallocate`로 크기를 잡고, loop 장치에 direct I/O로 붙여 `backing_dev`에 쓴다. 실패하면 로그만 남기고 스왑은 뒷받침 없이 켠다. `swapon_all`은 vendor 스크립트에서도 init 자신이 실행한다(`builtins.cpp`의 subcontext 표시가 false). `/data/per_boot`는 AOSP `init.rc`가 부팅이 끝날 때(`on property:sys.boot_completed=1`) 지난 폴더를 toolbox의 `rm -rf`로 지우고 `mkdir /data/per_boot 0700 system system encryption=Require key=per_boot_ref`로 다시 만든다. zram은 그보다 먼저(`on boot`) 켜지므로 그때는 폴더가 없다. 그 경로의 라벨은 `plat_file_contexts`에 `system_data_file`로만 있다. 폴더가 이미 다른 키로 있으면 `init`의 `make_dir_with_options`가 `FscryptSetDirectoryPolicy`에 실패해 `reboot_into_recovery --prompt_and_wipe_data`로 사용자 데이터 삭제를 묻는다(2026-11-12 검토에서 확인, `system/core` main의 `init/builtins.cpp`). 폴더는 init 자신만 만들 수 있다(vendor 스크립트의 `mkdir`은 `vendor_init`이 실행한다). loop 드라이버는 커널 스레드에서 파일을 읽고 쓰므로 `kernel`에 그 파일의 읽기와 쓰기가 있어야 한다.
4. Android 17의 mmd는 zram 설정, 재압축, writeback을 맡을 수 있지만 aconfig 플래그로 켜진다. fs_mgr의 `ShouldSkipZramSetup`은 `mmd.enabled_aconfig`가 `true`일 때만 `swapon_all`의 zram 설정을 건너뛰고, 이 이미지에는 그 속성이 없다(위 기준선 조사). mmd를 쓰려면 이미지의 aconfig 플래그 저장소를 바꾸고 mmd의 정책과 속성(`ro.zram.mark_idle_delay_mins`, `ro.zram.periodic_wb_delay_hours` 등)을 맞춰야 하는데, 그러면 writeback 시점을 DSA가 아는 것(앱이 열려 있는지, Doze인지)에 맞출 수 없다. 그래서 dsa-channeld가 결정하고 init이 쓰는 지금의 길을 따랐다.
5. 빈 페이지 보고는 이미 순서 0(4 KiB, 작은 백킹 페이지를 쓸 수 있는 Windows와 Linux)이고 지연이 없다(`page-reporting-no-delay.patch`). 남은 틈은 둘이다. 첫째, per-CPU 목록에 있는 빈 페이지는 버디 목록에 없어 보고되지 않는다. 둘째, Hyper-V는 VM 메모리를 64 KiB 클러스터로 들여온다(`FaultClusterSizeShift` 4). 보고된 4 KiB 페이지 옆의 페이지를 게스트가 다시 쓰면 클러스터 전체가 다시 커밋되는데, 게스트는 그 안의 다른 빈 페이지를 이미 보고한 것으로 표시해 두고 다시 내놓지 않는다. 그 페이지는 할당되었다가 다시 풀릴 때까지 VM에 남는다. 위 v0.2.2의 표에서 vm private가 게스트 사용보다 130-310 MiB 큰 것의 일부가 이것이라고 본다(가설이고, 재지 않았다). `vm.rs`의 주석("보고 순서는 클러스터 이상이어야 한다")과 지금의 순서 0이 어긋나는 것도 같은 문제다. 순서를 4로 올리면 클러스터와 맞지만 64 KiB 블록이 되지 않은 빈 조각은 돌아가지 않고, 클러스터를 4 KiB로 줄이는 것은 HCS가 받는지 확인하지 못했고 처음 쓰는 페이지마다 폴트가 16배가 된다. 그래서 순서와 클러스터는 두고, 회수 뒤에 모든 빈 페이지를 다시 보고하게 했다.
6. 호스트는 vmmem의 작업 집합을 다듬지 않는다(위 v0.2.2 조사). vmmem은 보호된 최소 프로세스이고, 다듬으면 게스트 페이지가 페이지 파일로 나가 다시 읽을 때 디스크를 읽는다. 호스트가 다듬는 것은 창 관리자와 렌더러이고, 유휴 구간마다 한 번뿐이었다.

**바꾼 것.**

1. 커널: `CONFIG_ZRAM_WRITEBACK`, `CONFIG_ZRAM_TRACK_ENTRY_ACTIME`. `patches/zram-recompress-keeps-access-time.patch`(재압축이 `ac_time`을 지킨다). `patches/page-reporting-rereport.patch`: 쓰기 전용 매개변수 `page_reporting.rereport`에 1을 쓰면 per-CPU 목록을 비우고(`drain_all_pages`), 보고 순서 이상의 빈 페이지에서 보고 표시를 지우고, 보고를 한 번 돌린다. 압축 정리 뒤의 빈 메모리는 큰 블록 몇 개라서 보고 횟수는 적다.
2. 이미지: fstab의 zram 줄에 `zram_backingdev_size=512M`. 새 system 스크립트 `dsa-zram-backing.rc`가 `post-fs-data`에서 `init.rc`와 똑같이 지난 부팅의 폴더를 지우고 같은 소유자와 그 부팅만의 키(`per_boot_ref`)로 다시 만든다. 처음 판은 폴더를 root 소유로, 기본 키로 만들었는데, 그러면 부팅이 끝날 때 `init.rc`의 `rm -rf`(uid system)가 폴더를 지우지 못하고 이어지는 `mkdir`이 키가 달라 데이터 삭제를 묻는다. 그래서 병합 전에 고쳤다. `init.rc`가 부팅 끝에 지우는 뒷받침 파일은 loop가 열어 두므로 Android가 멈출 때까지 그대로 쓰인다. 스왑된 페이지는 그 부팅의 키로만 암호화되어 부팅을 넘어 남지 않고, fs_mgr가 새로 잡는다. toolbox의 `rm`에는 그 폴더를 비우고 지우는 권한만 주었다(파일을 열 수는 없다). `memory.cil`에 `dsa_zram_backing_file`(init이 만들고, 커널이 읽고 쓰고, 다른 도메인은 열 수 없다)과 `rereport` 파일의 라벨, `plat_file_contexts`에 폴더의 라벨. `dsa-memory.rc`는 스왑을 켠 뒤 `writeback_limit_enable`을 켜고 예산은 주지 않는다. 그래서 dsa-channeld가 묻기 전에는 아무것도 쓰지 않는다.
3. dsa-channeld(`writeback.rs`): 30초마다 본다. 앱이 하나도 쓰이지 않은 지 10분이 지나고, 지난 실행에서 10분이 지났고, zram이 8 MiB 넘게 쥐고 있으면 그 실행의 예산(32 MiB와 오늘 남은 예산 중 작은 것)을 주고 init에 실행을 맡긴다. init은 예산을 주고, 30분 넘게 쓰이지 않은 페이지만 idle로 표시하고, 압축되지 않은 것부터(`huge_idle`) 그 다음 나머지(`idle`)를 쓰고, 예산을 0으로 되돌리고, zram을 압축 정리하고, 빈 페이지를 다시 보고한다. 데몬은 `bd_stat`의 쓴 양을 오늘의 몫에 더해 영구 속성(`persist.vendor.dsa.memory.writeback_day`)에 둔다. Android가 다시 시작해도 그날의 예산은 다시 생기지 않는다. 줄마다 쓴 양, 걸린 시간, zram 저장소의 전후, 디스크에 있는 양, 남은 예산을 로그에 남긴다. zram에 뒷받침 장치가 없으면 이유를 한 번 남기고 멈춘다. zstd 재압축은 그대로 회수마다 먼저 돈다.
4. 유휴 회수(앱이 닫힐 때와 창이 없을 때)의 끝에 `page_reporting.rereport`를 쓴다.
5. 창 관리자의 유휴 다듬기는 창이 없는 동안 5분마다 다시 돈다(`IDLE_TRIM_REPEAT`). Doze 동안에도 작업과 메모리 이벤트, 알림이 창 관리자의 작업 집합을 다시 채우는데, 지금까지는 다음 창이 열렸다 닫힐 때까지 그대로였다.
6. CI의 메모리 측정(PR #625): 창을 연 상태의 읽기에 "VM이 게스트 사용보다 더 쥔 것"(상주와 private, 중앙값)을 더했다. 그 다음 창을 닫고, 부팅 명령줄로 줄인 시간(앱 없이 30초 뒤, 60초 넘게 안 쓰인 페이지, `androidboot.dsa.zram_writeback_after`, `androidboot.dsa.zram_writeback_age`)으로 writeback을 기다린 뒤 다시 세 번 읽는다. job summary의 "After the window closes" 표에 창이 열렸을 때와 닫힌 뒤의 VM 상주, VM private, 게스트 사용, zram 저장소, zram의 압축 전 크기, 그리고 VM이 게스트 사용보다 더 쥔 것을 나란히 적고, 게스트 로그에서 읽은 writeback의 쓴 양과 저장소의 전후를 적는다. zram에 뒷받침 장치가 없으면 실패하고, 기다리는 동안 writeback이 돌지 않았으면 경고만 한다.

**SSD 쓰기 상한.** 한 번에 32 MiB(8192 페이지), 실행 사이 10분 이상, 하루 512 MiB(131072 페이지). 앱이 10분 넘게 쓰이지 않을 때만, 30분 넘게 쓰이지 않은 페이지만 쓴다. 뒷받침 파일은 512 MiB이고 `fallocate`라 처음에는 아무것도 쓰지 않는다. 한 번 쓴 페이지는 다시 읽힐 때까지 디스크에 있으므로 첫 긴 Doze 뒤에는 새로 차가워진 것만 쓴다. 매일 상한까지 써도 1년에 약 183 GiB로, 300 TBW SSD의 약 0.06%다. 32 MiB는 4 KiB 동기 쓰기 8192번이라 init이 1초 안팎 바쁜 것으로 본다(재지 않았다).

**기대하는 절감(재지 않았다).** 창 없는 Doze가 한두 시간 이어지면 zram 저장소 100-160 MiB 가운데 차갑게 남는 몫(Play 서비스의 SwapPss가 대부분이다)이 디스크로 나가, 저장소가 약 50-100 MiB 준다고 본다. 하루 예산 512 MiB는 압축비 약 3에서 메모리 약 170 MiB에 해당하므로 첫날 상한은 그것이다. 다시 보고는 per-CPU 목록의 몫(수 MiB)과 Hyper-V 클러스터로 다시 커밋된 빈 페이지를 돌려준다. 후자는 위 private와 게스트 사용의 차이(130-310 MiB)의 일부일 것으로 보지만 크기는 모른다. 창 관리자의 반복 다듬기는 수 MiB다.

**확인하지 못한 것.**

- 위 수치 모두. 이미지와 커널은 develop의 Image test와 Kernel test가 만든다. 메모리 측정의 "After the window closes" 표와 writeback 줄이 첫 수치다. CI는 KVM 위 crosvm이라 Hyper-V의 64 KiB 클러스터가 없고, 다시 보고의 효과는 per-CPU 목록 몫만 보인다. Windows에서는 Doze 몇 시간 뒤 `dsa memory`로 vm 상주, private, 게스트 사용을 견줘야 한다.
- SELinux가 enforcing일 때 fs_mgr가 `/data/per_boot/zram_swap`을 만들고 loop에 붙이는지, loop 드라이버의 읽기와 쓰기가 거부되지 않는지, `vendor_init`이 `rereport`와 `writeback`, `writeback_limit`에 쓸 수 있는지. 부팅 로그의 `avc` 줄과 dsa-channeld의 "zram has no backing file" 줄로 확인한다. 메모리 측정은 후자가 있으면 실패한다.
- `ro.boot.dsa.*`를 `vendor_init`이 읽어 `setprop`에 펼치는지. `dsa-display.rc`의 `ro.boot.lcd_density`와 같은 길이지만, 이 이름에 따로 확인하지 않았다.
- 앱이 다시 열 때 디스크에서 읽어 들이는 지연. writeback된 페이지는 VHDX 위 ext4 위 loop에서 동기로 읽힌다. 30분 넘게 쓰이지 않은 페이지만 내보내므로 드물다고 보지만, Play 스토어처럼 오래 닫혀 있다가 여는 앱의 첫 화면이 느려지는지 실기에서 봐야 한다.
- `rereport`가 Hyper-V의 이미 돌려받은 범위를 다시 받는 비용. hv_balloon은 범위마다 hypercall 묶음 하나이고 압축 정리 뒤의 빈 메모리는 큰 블록이라 적다고 본다.

### 커널 slab의 내역을 root로 읽기, 커널과 system_server 줄이기 (2026-11-11, v0.2.4 대상)

**기준.** 위 유휴 기준선의 수치(PR #622와 #626, 소유자 PC, v0.2.2, Google Play)가 출발점이다. 큰 몫은 회수 못 하는 slab 100, vmalloc 60, 페이지 테이블 40, 커널 스택 21 MiB(스레드 1347개, 그중 ext4-rsv-conversion 75개), system_server PSS 131 MiB(실제 비용 76 MiB)다. 이 절의 작업은 브랜치 `feat/slab-system-server`에서 했고, 이 PC에서 빌드, 시험, 부팅을 하지 않았다. 읽은 소스: WSL 커널 `linux-msft-wsl-6.18.54.1`의 `arch/x86/configs/config-wsl`, `fs/ext4/super.c`, `fs/ext4/page-io.c`(GitHub의 원본을 `.scratch/`에 받아 읽었다), 이미지의 Android 16 `plat_sepolicy.cil`(`proc_slabinfo`, `proc_vmallocinfo`의 레이블, shell의 `debug_prop` 설정 권한, MLS 제약).

**slab을 캐시별로 읽지 못했던 까닭.** 둘이 겹쳤다. config-wsl이 `CONFIG_SLUB_DEBUG`를 꺼서 `/proc/slabinfo`가 없고 `/sys/kernel/slab/*`에는 객체 수와 slab 수가 없다. 있어도 `/proc/slabinfo`와 `/proc/vmallocinfo`는 root만 읽는 0400이다(SELinux는 shell에게 `proc_slabinfo` 읽기를 허락하지만 DAC가 막는다). user 빌드라 `adb root`가 없다.

**바꾼 것: 재는 쪽.**

1. 커널에 `CONFIG_SLUB_DEBUG=y`(검사는 켜지 않는다, `CONFIG_SLUB_DEBUG_ON` 꺼짐). 비용은 캐시마다 카운터 몇 개다.
2. `dsa-channeld --memory-report`. init이 root로, 읽기만 하는 자기 도메인(`dsa_memory_report`, `channeld.cil`, 앱의 `/proc` 항목을 읽으려고 `mlstrustedsubject`)과 `readproc` 그룹으로 띄운다. 개발자 모드가 켜져 있을 때 shell이 `debug.dsa.memory_report`를 1로 두면 돈다. 커널 로그에 `memory report:` 줄로 쓴다: `/proc/meminfo`의 커널 항목, slab 캐시 상위 40개와 쓰지 않는 몫, vmalloc을 부른 함수별 합(주소는 쓰지 않는다), 커널 스레드 종류별과 프로세스별 스레드 수(스레드마다 커널 스택 16 KiB), 페이지 테이블 상위 15개, 살아 있는 cgroup과 지워졌지만 메모리를 쥔 cgroup의 수, dm-bufio 캐시(dm-verity 해시 블록) 크기.
3. CI의 메모리 측정(PR #625의 boot check)이 읽기 직후 보고를 받아 `memory.md`와 `memory.json`에 "The guest kernel's memory" 표를 더한다. system_server도 함께 적는다: `dumpsys meminfo -d <pid>`의 App Summary와 binder 객체 수, 스레드 이름(숫자를 `#`으로 묶은 모양별 수), `dumpsys -l`의 서비스 목록, `pm list features`, ART 힙 설정, `am dumpheap`의 결과. 원본 파일은 artifact `memory-measurement`의 `memory-kernel*.txt`, `memory-system-server.txt`, `memory-services.txt`, `memory-features.txt`다.
4. 사용자 PC에서 같은 보고를 보려면(개발자 모드): `adb shell "setprop debug.dsa.memory_report 0; setprop debug.dsa.memory_report 1"` 뒤 `adb logcat -d -b kernel | grep "memory report:"`.

**바꾼 것: 줄이는 쪽.**

| 변경 | 무엇이 주나 | 기대 절감(재지 않음) |
|---|---|---|
| 커널 패치 `ext4-rsv-conversion-read-only.patch`: 읽기 전용 장치를 읽기 전용으로 붙인 ext4는 변환 워크큐를 만들지 않고, 읽기와 쓰기로 다시 붙일 때 만든다. 해제, sync, 쓰기 완료가 워크큐 없는 마운트를 견딘다 | APEX 마운트마다 하나씩이던 rescuer 스레드 75개(task_struct, 커널 스택 16 KiB, 워크큐 구조) | 2-3 MiB, 스레드 75개 |
| Linux와 macOS 호스트도 Windows의 부팅 메모리 설정(`swiotlb=2048`, `kfence.sample_interval=0`, dentry·inode·TCP·UDP 해시 크기)을 준다. 상수는 `dsa-host-core`로 옮겼다 | Linux 게스트의 해시 표(3 GiB에서 약 8 MiB), 메모리가 4 GiB를 넘는 VM의 64 MiB 바운스 버퍼 | Linux 게스트에서 약 8 MiB. Windows는 이미 이 값이다. CI의 수치가 Windows 사용자 게스트의 커널 비용과 같은 조건이 된다 |
| Wi-Fi Direct, Wi-Fi Aware, Wi-Fi RTT, Thread 기능을 거둔다(`unavailable-features.xml`). 게스트의 Wi-Fi는 virt_wifi(호스트 네트워크 위의 station 하나)이고 Thread HAL은 이미 뺐다 | system_server의 WifiP2pService, WifiAwareService, RttService, Thread 서비스(각자 스레드, 상태 기계, 힙) | 2-5 MiB |
| `dalvik.vm.heapmaxfree` 8m에서 4m | 힙이 가장 큰 프로세스(system_server, Play 서비스, 화면의 앱)가 GC 사이에 늘어나는 폭. 이 프로세스들은 배경으로 가지 않아 ART가 줄이지 않는다 | 4-8 MiB. 비용은 이 프로세스들의 GC가 두 배 잦아지는 것(동시 GC, 멈춤 1 ms 안) |
| `vm.vfs_cache_pressure` 100에서 200 | 회수(작업 집합 trim 포함) 때 dentry와 inode를 두 배 쉽게 거둔다. 유휴 회수는 원래 모두 버린다 | 회수 가능한 slab이 앱을 쓰는 동안 더 빨리 돌아온다. 크기는 덤프가 보여 준다 |

Windows 게스트 기준 합은 약 8-16 MiB로 본다. 250 MiB 목표에 견주면 작다. 이 변경의 주된 값은 다음 측정에서 slab 100 MiB와 vmalloc 60 MiB가 무엇인지 처음으로 보인다는 데 있다.

**살펴보고 바꾸지 않은 커널 설정과 그 까닭.**

- `CONFIG_SLAB_MERGE_DEFAULT`. config-wsl이 끈다(보안 강화: 캐시를 섞지 않아 힙 공격을 어렵게 한다). 켜면 같은 모양의 캐시가 합쳐져 캐시마다 남는 부분 slab과 CPU별 slab이 준다. 수 MiB에서 10 MiB 남짓을 볼 수 있지만 보안 강화를 푸는 일이라 소유자가 정한다. 덤프의 `slab-total`의 쓰지 않는 몫이 이 판단의 근거다. 덤프의 캐시 이름도 합쳐진 이름으로 바뀌므로 내역을 먼저 본 뒤에 정하는 것이 맞다.
- `CONFIG_NR_CPUS=512`, `CONFIG_NODES_SHIFT=10`(NUMA 노드 1024). per-CPU와 노드별 할당은 실제 CPU와 노드 수로 잡히고, 정적 배열과 `cpumask`, `nodemask`만 커진다. 합쳐 1 MiB 안으로 본다. 큰 호스트에서 VM에 프로세서를 많이 주는 경우를 막을 위험이 더 크다.
- `CONFIG_AUDIT`. 태스크마다 audit 문맥(약 1 KiB, 1347개면 약 1.3 MiB)을 잡지만 SELinux 거절이 logd의 auditd로 가는 길이다.
- BTF는 netbpfload가 쓰므로 남긴다(위 기준선과 같다). ftrace, debugfs도 perfetto와 atrace 때문에 남긴다.
- dm-verity의 kverityd와 kdmflush 스레드. dm 테이블은 fs_mgr와 apexd가 만들므로 DSA가 정하지 않는다. dm-bufio 캐시 크기(`dm_bufio.max_cache_size_bytes`, `max_age_seconds`)는 덤프의 `bufio` 줄을 본 뒤 정한다. 기준선의 "이름 없는 것 64 MiB"가 이 캐시일 수 있다(dm-bufio는 4 KiB 블록을 slab이 아니라 페이지로 잡는다).
- netd의 BPF 맵. 미리 할당되는 해시 맵은 vmalloc에 잡힌다(덤프에 `bpf_map_area_alloc`로 보일 것이다). 크기는 netd와 Connectivity 모듈이 정해서 이미지 설정으로 바꿀 수 없다.
- binder 버퍼. 프로세스마다 1 MiB 남짓을 가상으로 매핑하고 쓰는 페이지만 잡으므로 바꿀 것이 없다. binder 객체의 slab은 덤프가 보여 준다.
- 공유 워크큐 하나로 ext4 변환을 모으는 안. loop 위의 쓰기 가능한 ext4가 아래 ext4의 변환을 기다리는 경우 한 줄로 선 작업이 서로를 기다릴 수 있어 택하지 않았다. 읽기 전용 장치일 때만 만들지 않는 쪽은 그런 의존이 없다.

**system_server: 설정과 오버레이로 할 수 있는 것.** Android 16과 17의 `SystemServer.startOtherServices`는 서비스 대부분을 기능(`hasSystemFeature`)으로 가르고, `config_` 자원으로 가르는 것은 적다. 패키지 이름 문자열로 켜지는 서비스(content capture, app prediction, smartspace, search UI, translation, music recognition, system captions, ambient context, rotation resolver, wallpaper effects)는 AOSP의 `config.xml`이 비워 두므로 이미 시작하지 않는다(Pixel의 GMS 오버레이가 채우는 값이다). 그래서 기능을 거두는 쪽이 이번에 할 수 있는 거의 전부였다. 기능이 남은 것 가운데 일부러 남긴 것: 인쇄(`android.software.print`, 앱의 인쇄를 호스트 프린터로 잇는 길), 백업, 동반 기기(CDM이 없으면 `getSystemService`가 null이라 죽는 앱이 있다), MIDI(앱 사이의 가상 MIDI), 배경 화면 서비스(`config_enableWallpaperService`를 끄면 `WallpaperManager`를 부르는 앱이 `DeadSystemException`으로 죽는다), 자동 완성과 자격 증명(비밀번호 관리자와 패스키). 어느 것을 끄면 얼마가 주는지는 `dumpsys meminfo`로 나뉘지 않으므로, 하나씩 끈 이미지로 재야 한다.

**system_server: 프레임워크 빌드가 있어야 하는 것.** Framework 빌드(`framework.yml`)는 이미지의 빌드와 같은 소스에서 라이브러리 몇 개만 만들고 `services.jar`를 만들지 않는다. 다음은 모두 `frameworks/base`의 `services.jar`를 고쳐야 한다:

- 서비스를 시작하지 않거나 늦게 시작하기: 전화 프로세스(`com.android.phone`, 영구 프로세스라 system_server가 바로 다시 띄운다), WebView zygote(`WebViewUpdateService`가 부팅 때 띄운다, PSS 6.9 MiB), 텔레포니 레지스트리, 음성 상호작용. 시작하지 않을 때는 `getSystemService`가 null을 돌려 죽는 앱이 없게 빈 서비스를 남겨야 한다.
- 필요한 빌드: 이미지의 빌드 번호와 같은 `frameworks/base` 체크아웃(Framework 빌드가 이미 받는 소스), `m services`로 `services.jar`, 그리고 system_server의 미리 컴파일한 코드(`/system/framework/oat/x86_64/services.odex`, `.vdex`, `.art`). 미리 컴파일한 것을 jar와 함께 바꾸지 않으면 odrefresh가 첫 부팅에 기기에서 다시 컴파일한다(부팅이 수십 초 길어지고 `/data`에 둔다). 바꾼 jar는 이미지 서명(시스템 파티션의 dm-verity와 vbmeta)에 다시 들어가야 하는데, 이 부분은 지금 make-image가 시스템 파일을 바꿀 때와 같은 길이다. CI 비용은 Framework 빌드에 `services` 대상 하나를 더하는 것(수십 분)이다.
- zygote 프리로드 줄이기. `/system/etc/preloaded-classes` 목록만 고치면 거의 바뀌지 않는다: 프리로드되는 클래스 대부분이 부팅 이미지(`boot.art`)에 이미 들어 있고, 부팅 이미지는 빌드의 부팅 이미지 프로필로 dex2oat가 만든다. 부팅 이미지를 다시 만들려면 프레임워크 빌드가 필요하다. 위 기준선의 까닭(그 페이지를 모든 앱이 나눠 쓴다)도 그대로라 이번에는 하지 않았다.
- system_server의 힙 덤프. user 빌드에서 `am dumpheap`은 디버그 가능하지 않은 프로세스를 거절하고, perfetto의 Java 힙 그래프도 user 빌드에서는 profileable 앱만 받는다. 서비스별 힙을 보려면 `ro.debuggable=1` 시험 이미지가 있어야 한다. CI는 시도하고 거절된 답을 보고에 적는다.

**ART 힙 설정.** `heapmaxfree`만 바꿨다(위 표). `heaptargetutilization` 0.75와 `heapminfree` 512k는 이미 1 GiB 휴대전화의 값이다. `heapgrowthlimit`과 `heapsize`는 늘어날 수 있는 한도일 뿐 잡는 메모리가 아니므로, 앱이 쓸 수 있는 메모리를 줄이지 않게 그대로 둔다. `heapstartsize`는 첫 GC 전까지만 의미가 있어 두었다.

**확인하지 못한 것.**

- 위 모든 절감은 기대값이다. Image test(커널은 이 커밋에서 만든 것)의 메모리 측정이 처음 돌 때 덤프와 함께 잰다.
- 덤프가 실제로 나오는지: SELinux enforcing에서 `dsa_memory_report`가 `/proc/<pid>`, `/sys/fs/cgroup/cgroup.stat`, `/sys/module/dm_bufio/parameters/current_allocated_bytes`를 읽을 수 있는지, init이 `debug.` 속성 변경으로 서비스를 띄우는지, `logcat -b kernel`이 `/dev/kmsg`에 쓴 줄을 보여 주는지. 안 나오면 측정은 실패하지 않고 job summary에 경고와 까닭을 적고, `memory-kernel-log.txt`에 커널 로그를 남긴다.
- ext4 패치가 커널 빌드에 붙고 APEX 마운트에서 스레드가 사라지는지: 덤프의 `threads kernel ext4-rsv-conver` 줄이 없어져야 한다. `/data`가 ext4면 그 마운트의 하나는 남는다.
- 거둔 Wi-Fi 기능을 찾는 앱이 그 하드웨어가 없는 기기처럼 동작하는지.

## R27. 호스트 주소 변환: 행정 경계 데이터 고르기 (FR-35)

FR-35의 주소 변환(`Geocoder`)을 호스트가 무엇으로 답할지 2026-11-10에 조사했다. 처음에는 공개 서버(Nominatim, `CLGeocoder`)를 썼으나, 소유자가 같은 날 FR-35을 바꿨다(PR #579). Google Play가 없을 때만 DSA가 답하고, 호스트에 둔 행정 경계 데이터로 좌표를 시, 구, 동 수준의 주소로 바꾸며, 서버와 키 없이 위치가 밖으로 나가지 않아야 한다. 아래는 그 조건으로 다시 고른 결과다.

### 서버 쪽 백엔드를 쓰지 않는 까닭

- Windows `Windows.Services.Maps.MapLocationFinder`: Microsoft 문서가 지도 인증 키(`MapService.ServiceToken`, Bing Maps 키)를 요구하고, 이 네임스페이스를 사용 중단으로 표시하며, Bing Maps for Enterprise가 퇴역하면 데이터를 더 받지 못한다고 적는다.
- OpenStreetMap Nominatim(공개 서버): 키는 없지만 사용 정책이 초당 1회, 앱 식별 User-Agent, 출처 표시를 요구하고, 많은 설치본의 기본값으로 쓰는 것을 막는다. 위치가 OSMF 서버로 간다.
- macOS `CLGeocoder`: 위치를 Apple 서버로 보낸다. FR-35의 "위치가 밖으로 나가지 않는다"에 맞지 않아 macOS도 같은 데이터를 쓴다.
- Linux: GeoClue는 위치만 주고 주소 변환은 없다.

### 데이터 후보

| 데이터 | 범위 | 라이선스 | 판단 |
|---|---|---|---|
| vuski/admdongkor `ver20261001` (통계청 SGIS 행정동 경계 가공본) | 한국 행정동 3,559개, 시도/시군구/읍면동 이름 | 데이터는 CC BY 4.0, 원자료 출처 표시(공공누리 제1유형) 의무 유지 | 채택. 최신이고 WGS84 GeoJSON이며 `adm_nm`에 시도부터 동까지 한국어 이름이 다 있다 |
| geoBoundaries gbOpen KOR ADM3 | 한국 읍면동 3,504개 | 공공누리 제1유형(KoStat 원자료) | 보류. 같은 원자료이고 대표 연도가 더 오래되었다 |
| geoBoundaries KOR ADM2 | 시군구 229개 | CC BY 3.0(citypopulation.de) | 쓰지 않음. 행정동에 시군구가 이미 들어 있다 |
| 행정안전부 도로명주소 구역 도형, 브이월드 | 더 정밀한 행정동 경계 | 공공누리 | 쓰지 않음. 신청이나 로그인이 필요해 스크립트로 고정해 받을 수 없다 |
| Natural Earth 5.1.2 admin-1, admin-0, populated places (1:10m) | 세계 시도급 4,596개, 나라 258개, 도시 7,342개, 이름 26개 언어 | 퍼블릭 도메인 | 채택. 세계의 나라, 시도, 도시 |
| OSM 파생 데이터(ODbL) | 세계 상세 경계 | ODbL(출처 표시, 파생 데이터베이스의 동일 조건 공유) | 쓰지 않음. 위 두 데이터로 요구 범위를 채우고, 파생 데이터베이스를 배포물에 넣을 때의 조건이 더 무겁다 |
| GeoNames cities | 세계 도시 | CC BY 4.0 | 쓰지 않음. Natural Earth populated places가 퍼블릭 도메인이고 번역 이름이 있다 |

세계의 "시" 수준은 경계가 아니라 도시 점으로 채운다. Natural Earth에는 이름 있는 도시 경계가 없고, geoBoundaries의 세계 ADM2(CGAZ)는 나라마다 라이선스가 섞여 있고 크기가 수백 MB다. 그래서 세계에서는 시도 경계 안의 좌표에 같은 나라에서 가장 가까운 도시(50 km 이내)를 시로 붙인다. 한국은 행정동 경계가 시, 구, 동을 모두 준다.

### 방법

- `dsa/host/core/geodata/build-geodata.py`(표준 라이브러리만 쓰는 스크립트)가 네 GeoJSON을 커밋 해시로 고정한 주소에서 받아 SHA-256을 확인하고(`.scratch/geodata/`에 캐시), 경계를 Douglas-Peucker로 줄인 뒤 한 파일 `address-boundaries.bin`(형식은 스크립트 머리말)과 출처 표시 `NOTICE.txt`로 쓴다. 좌표는 1e-5도 단위 정수의 차분을 가변 길이로 담는다. 허용 오차는 한국 행정동 15 단위(약 15 m), 세계 시도 1000 단위(약 1 km)다.
- 한국 행정동 이름은 `adm_nm`("경기도 수원시장안구 파장동")에서 나눈다. 시도는 `admin_area`, 시는 `locality`(특별시, 광역시, 특별자치시는 그 자체, 도에서는 시나 군), 구는 `sub_locality`(광역시의 군 포함), 읍면동은 `thoroughfare`와 `feature_name`이다. 한 낱말로 붙은 "수원시장안구"는 "수원시"와 "장안구"로 나눈다.
- 빌드 뒤 스크립트가 알려진 좌표(서울시청, 수원 장안구, 파리, 맨해튼, 도쿄역)를 다시 읽어 시도와 시, 구를 확인하고, 틀리면 실패한다.
- 설치본은 이 파일을 호스트 프로그램 옆에 둔다. Windows는 설치 폴더의 `geodata\`, Linux는 `/usr/lib/dsa/geodata/`, macOS는 `DSA.app/Contents/Resources/geodata/`. `build.ps1`, `build-packages.sh`, `build-app.sh`가 스크립트를 부르거나 미리 만든 폴더를 받는다.
- 호스트(`dsa_host_core::boundaries`, `geocode::BoundaryGeocoder`)는 첫 역방향 조회 때 파일을 읽어 층마다 격자(전형적인 영역 크기, 0.01도에서 2도)를 만들고, 칸의 후보 중 상자에 드는 영역만 홀짝 규칙으로 점-다각형 판정을 한다. 행정동 층에서 찾지 못하면 시도 층, 어디에도 없으면 15 km 안의 가장 가까운 도시(해안선 단순화로 바다 쪽에 남은 해안 좌표)를 쓴다. 정방향 조회(주소를 좌표로)는 파일을 읽지 않고 빈 결과로 답한다. 10분 동안 조회가 없으면 메모리에서 내린다.
- 언어는 요청의 BCP 47 태그로 고르고(번체 중국어는 `zht`), 없으면 영어, 그다음 자체 이름이다. 한국 행정동은 한국어 이름만 있으므로 나라 이름만 언어를 따른다. 주소 한 줄은 한국어, 일본어, 중국어에서 나라부터 공백으로, 다른 언어에서 작은 단위부터 쉼표로 잇는다.

### 결과

| 항목 | 값 |
|---|---|
| 원본 GeoJSON 합계 | 108,025,126 바이트(한국 34,652,038, admin-1 40,726,851, admin-0 13,287,234, 도시 19,359,003) |
| 경계 점 수 | 2,032,871 → 658,897(한국 285,435, 세계 373,462) |
| 영역 | 한국 행정동 3,559, 세계 시도 4,523(단순화 뒤 남은 것), 도시 7,342 |
| 이름 | 15,452개, 문자열 174,039개 |
| `address-boundaries.bin` | 6,866,741 바이트, SHA-256 `56db00caf885de4db24e7574e42bc53f6c3c78603227eea6e1013d7faf316dd9` |
| 빌드 시간 | 약 20초(이 PC, Python 3.13, 캐시된 원본) |

서울시청 좌표(37.5663, 126.9779)는 "서울특별시 중구 명동"으로 나온다. 행정동 경계라서 법정동(소공동)이 아니라 행정동(명동)이다.

### 확인하지 못한 것

- Rust 쪽 조회 시간과 메모리는 실제 파일로 재지 않았다. 이 PC에서는 빌드와 시험을 하지 않는다. 단위 시험은 3,600개 행정동 크기의 합성 데이터에서 조회 한 번이 5 ms 아래인지(디버그 빌드)만 본다. 파일을 읽은 동안의 메모리는 점 약 5.3 MB(8바이트 × 658,897)와 문자열 약 3 MB로 어림한다.
- 세 호스트의 설치본에서 실제 앱이 주소를 받는지 확인하지 않았다(FR-35의 수동 확인).
- Google apps 이미지에서 `ro.boot.dsa.gapps=on`일 때 정적 오버레이의 `requiredSystemPropertyName`이 패키지 스캔에서 적용되어 Google의 주소 변환이 묶이는지, 실제 이미지로 확인하지 않았다.
- 단순화로 경계 근처(약 15 m, 세계는 약 1 km) 좌표가 이웃 영역으로 갈 수 있다. 행정동 경계 사이의 틈에 든 좌표는 시도와 가까운 도시로만 답한다.
- 행정동 데이터는 해마다 바뀐다. 갱신은 스크립트의 고정 주소와 해시를 바꾸는 변경으로 한다.

## R28. 게스트 KeyMint가 호스트의 루트 키를 쓰게 하는 길 (FR-35)

### 확인한 자료

- 두 빌드의 매니페스트(`manifest_15581820.xml`, `manifest_16373615.xml`, SHA-256이 잠금과 같다)와 거기서 고정한 커밋의 소스. 프로젝트마다 그 커밋 하나를 받았다(`git fetch --depth=1`, `.scratch/fr36-aosp/<android>/`). `hardware/interfaces`(16 `aa229558`, 17 `0162af69`), `system/keymint`(16 `748182e1`, 17 `cfeefc94`), `device/google/cuttlefish`(16 `4d368849`, 17 `283645aa`), `system/sepolicy`(16 `43e4494a`, 17 `e066568e`), `system/apex`(16 `97548ed5`, 17 `ce2bb9f7`), `system/core`(16 `e9d1fa37`의 `init`), `external/rust/crates/openssl`(16 `01a619f8`, 17 `4dcd5205`), `external/boringssl`, `frameworks/native`의 `libs/binder/rust`, `system/librustutils`, `external/rust/android-crates-io`의 상자 폴더.
- 16 x86_64 대상 파일(`aosp_cf_x86_64_only_phone-target_files-15581820.zip`)의 `VENDOR/apex/com.android.hardware.keymint.rust_nonsecure.apex`(풀어서 `apex_payload.img`의 파일과 각 ELF의 `DT_NEEDED`), `VENDOR/etc/selinux/vendor_file_contexts`, `META/vendor_filesystem_config.txt`, `VENDOR/lib64`.

### 찾은 것

- 이미지의 KeyMint는 `hardware/interfaces/security/keymint/aidl/default`의 `apex` 모듈 `com.android.hardware.keymint.rust_nonsecure`다. 바이너리는 `android.hardware.security.keymint-service.nonsecure`(`rust_binary`, `main.rs`), TA는 `libkmr_ta_nonsecure`(`ta/`)다. APEX의 rc는 `service vendor.keymint-default ...`, `class early_hal`, `user nobody`이고 `group` 줄이 없다. init은 `group`이 없으면 gid를 바꾸지 않으므로(`system/core` `init/service_utils.cpp`의 `if (attr.gid)`) 위 서비스는 gid 0으로 돈다.
- 루트 KEK는 `ta/soft.rs`의 `Keys::root_kek`가 주는 16바이트 0이고, `kek_context`는 기본값(빈 값)이다. 키 덩어리는 그 맥락을 `kek_context`로 적고(`system/keymint` `common/src/keyblob.rs`), 열 때 그 맥락으로 `root_kek`를 다시 부른다(`ta/src/lib.rs`의 `keyblob_parse_decrypt_backlevel`).
- 갱신이 필요하다는 판단은 `ta/src/lib.rs`의 `keyblob_parse_decrypt`가 한다. 16은 OS 판과 패치 수준만 본다. 17은 `RetrieveKeyMaterial::kek_context_is_outdated`(기본 `false`)를 더해, 그것이 참이면 `KEY_REQUIRES_UPGRADE`를 답하고 `upgrade_key`(`ta/src/keys.rs`)가 새 맥락과 루트 키로 다시 싼다. 16에는 이 갈고리가 없다.
- APEX의 `file_contexts`는 바이너리를 `hal_keymint_default_exec`으로 붙인다. `system/sepolicy`의 `vendor/hal_keymint_default.te`가 `hal_server_domain(hal_keymint_default, hal_keymint)`이므로 그 영역은 `hal_keymint_server`에 든다. Cuttlefish의 `vendor_file_contexts`는 `/vendor/bin/hw/android\.hardware\.security\.keymint-service\.nonsecure`를 `hal_keymint_rust_exec`으로 붙이므로, 같은 이름으로 vendor에 두면 다른 영역이 된다.
- APEX의 VINTF 조각은 셋이다. `android.hardware.security.keymint-service.xml`(IKeyMintDevice 4/17은 5, IRemotelyProvisionedComponent 3), `secureclock-service.xml`, `sharedsecret-service.xml`. `kmr_hal`의 `ALL_HALS`가 이 넷을 등록한다. APEX는 `etc/permissions/android.hardware.hardware_keystore.xml`도 가진다.
- APEX의 바이너리는 Rust 상자를 공유 라이브러리(`*.dylib.so`, APEX의 `lib64`)로 링크한다. 그 밖에 `libcrypto`, `libssl`, `libcutils`, `libbase`, `libc++`, `liblog`, `libbinder_ndk`가 필요하다. 16의 vendor에는 `libssl.so`만 없다. 17은 업스트림 바이너리가 이미 `prefer_rlib: true`다.
- apexd는 선택 속성 값이 `none`이면 그 모듈의 APEX를 하나도 쓰지 않는다(`apexd/apex_file_repository.cpp`의 `select_filename == "none"`, 16과 17 같다).

### 결정

- `hardware/interfaces` 패치(16, 17 같은 내용): `ta/host_key.rs`의 `HostKeys`가 `/dev/dsa_keymint/root_key`를 처음 루트 키가 필요할 때 읽고(서비스 시작부터 최대 30 s 기다린다), 프로세스가 끝날 때까지 둔다. 키가 있으면 새 덩어리는 그 키와 맥락 `dsa-host-root-key-v1`을 쓰고, 빈 맥락의 덩어리는 0 키로 열되 오래된 것으로 답한다. 키가 없으면 업스트림과 같다. `Android.bp`에 Rust 상자를 정적으로 링크한 `dsa-keymint` 바이너리를 더하고, 트리에 키와 인증서가 없는 APEX 모듈을 뺀다.
- `system/keymint` 패치(16만): 17의 `kek_context_is_outdated` 코드를 그대로 가져온다.
- 이미지: `/vendor/bin/hw/dsa-keymint`를 `hal_keymint_default_exec`으로 붙여 APEX와 같은 영역에서, 같은 서비스 이름으로 돌린다(`user nobody`, `group nobody`). `libssl.so`, VINTF 조각 셋, 기능 파일을 함께 두고, `androidboot.vendor.apex.com.android.hardware.keymint=none`으로 APEX를 쓰지 않는다. APEX 파일은 이미지에 남는다.

### 확인하지 못한 것

- 빌드 전부. 축소 트리에서 vendor Rust 바이너리를 빌드한 적이 없다. 잠금에 더한 프로젝트와 상자는 Android.bp의 의존을 정적으로 따라가 고른 것이고, AIDL Rust 백엔드, vendor 변형의 LLNDK 스텁, `TARGET_COPY_OUT_VENDOR := vendor`의 설치 경로, 축소 트리의 clippy가 통과하는지는 Framework build가 처음 보인다.
- 17 대상 파일의 vendor에 `libssl.so`가 없는지와 그 APEX의 내용. 16 것만 풀어 보았다. `make-image.py`가 바이너리의 `DT_NEEDED`를 vendor와 LLNDK에 대조하므로 빠진 것은 이미지 빌드가 멈춘다.
- 실기 동작: 기존 설치의 키가 모두 갱신되는지, vold의 메타데이터 키 갱신, 키가 없는 부팅에서 호스트 키로 싼 덩어리가 실패하는 모습.

## R29. v0.2.1부터 창 크기 변경이 느려진 까닭: 펜스마다 매핑된 메모리 전체를 다시 읽었다 (FR-4, PR-3)

**기준.** 소유자 PC(Windows 11 Pro 26300, x64, Intel Arc, 2880x2880 프리폼 디스플레이)에서 v0.1.9부터 v0.2.2까지 남은 로그를 읽었다. 호스트: `%LOCALAPPDATA%\DSA\logs\dsa-app-window.log`(`stage=app.summary`와 창을 닫을 때의 요약), `dsa-wm.log`(`stage=wm.summary`), `C:\ProgramData\DSA\logs\dsa-hostd.log`(`stage=service.forwarded`). 게스트(Android 17, v0.2.2, 부팅 뒤 약 80분, Google Play 창 하나): adb로 읽기만 했다(`logcat -d -b all`, `dumpsys gfxinfo com.android.vending [framestats]`, `getprop`). 이 조사에서 빌드하거나 실행하지 않았고, 설치된 DSA와 바탕 화면은 건드리지 않았다. 로그 시각은 UTC이고 설치 로그 파일의 시각은 KST다. 그래서 v0.2.0은 11-09 10:16 UTC, v0.2.1은 11-09 19:26 UTC, v0.2.2는 11-11 00:35 UTC에 설치됐다.

### 로그로 본 크기 변경의 기다림

| 시점 | 창을 닫을 때의 요약(크기 변경 수, 새 크기의 프레임까지 중앙값, 95번째, 최댓값) |
|---|---|
| 11-08 12:21 (v0.1.9) | 6번, 80 ms, 344 ms, 344 ms. `waited=` 54-344 ms |
| 11-09 19:38-21:30 (v0.2.1) | 1-2번씩, 949-3172 ms |
| 11-10 01:32-02:12 (v0.2.1) | 784-1612 ms, 최대 2416 ms |
| 11-11 00:42 (v0.2.2) | 2284 ms(최대 7550 ms), 795 ms(최대 1126 ms) |

v0.2.0이 설치돼 있던 동안(11-09 10:16-19:26 UTC)에는 크기 변경 기록이 없다. 느려진 것은 모두 v0.2.1 뒤다.

### 한 번의 크기 변경을 단계로 나눈 것

task 19(Google Play), 1079x1563, 2026-11-11 01:57:18 UTC. 호스트와 게스트 줄은 `utc`로 맞췄다.

| 단계 | 근거 | 걸린 시간 |
|---|---|---|
| 호스트가 새 크기를 묻고 서비스가 넘김 | `service.forwarded took=0.1` | 0.1 ms |
| 게스트 태스크 크기 변경(에이전트가 적용하고 경계가 바뀜) | `agent.summary applied=4.3 bounds=23.9` | 24 ms |
| 앱의 다시 배치와 다시 그리기 | `wm_relaunch_resume_activity`, `finishDrawing of relaunch ... 303ms`. 다시 시작하지 않은 변경(01:57:09-11)은 `WindowInsets changed`에서 `reportDrawFinished`까지 170-250 ms | 170-416 ms |
| hwcomposer가 새 크기 프레임을 기다림 | `hwc.summary since_bounds=504.9 held=493.3 late=false` | 493 ms(앱이 그 크기로 그린 프레임을 기다린 시간. `late=false`라 500 ms 정착 시한으로 보낸 것이 아니다) |
| hwcomposer 버퍼 다시 만들기, 렌더러 ColorBuffer | `task 19's buffers are now ...` 줄은 같은 밀리초 안 | 1 ms 미만 |
| 창 관리자 텍스처, 앱 창 표시 | `wm.summary create=0.3`, `app.summary resize_buffers=0.0 present=0.1` | 1 ms 미만 |
| 전체 | `app.summary waited=717.6` | 718 ms |

v0.1.9의 같은 줄(11-08 12:20)은 `waited=53.8-80.3`이다. 커진 단계는 앱이 새 크기로 그리는 시간 하나다. 호스트 쪽과 hwcomposer, 렌더러의 버퍼, 창 표시는 모두 1 ms 안팎으로 그대로다. 드래그 동안 호스트는 앞의 요청에 프레임이 오기 전에는 다음 크기를 덜 보내므로, 한 단계가 느리면 다음 크기의 기다림에 그만큼이 더해진다(`a task window keeps its size: no ... frame came in 2009-2197 ms`가 여러 번 있다).

### 앱의 프레임이 느린 까닭

`dumpsys gfxinfo com.android.vending`: 프레임 13380개 가운데 13367개가 늦었다. 중앙값 150 ms, 90번째 200 ms, GPU 시간은 모두 1 ms 이하다. "Slow issue draw commands" 13351개, "Slow UI thread" 7517개. `framestats`로 보면 프레임마다 `IssueDrawCommandsStart`에서 `SwapBuffers`까지 82-100 ms이고, `DequeueBufferDuration`은 3-8 us, `QueueBufferDuration`은 0.16-0.54 ms다. 곧 RenderThread가 GL 명령을 ANGLE과 게스트 Vulkan 드라이버로 내보내는 동안 기다린다. 크기를 바꾸면 앱은 두세 프레임(동기화로 취소된 한 번, 다시 그린 한 번, 다시 시작하는 앱이면 그 첫 프레임)을 그려야 새 크기 프레임을 내므로 300-500 ms가 된다.

그 동안 드라이버가 하는 일은 guest/mesa 0005(`94262816`, v0.2.0과 v0.2.1 사이)다. 0005는 게스트가 사본을 두는 호스트 가시 메모리를 coherent로 알리고, 앱이 펜스가 신호된 것을 처음 볼 때마다(`vkGetFenceStatus`, 동기화 fd), 그리고 `vkWaitSemaphores`, `vkDeviceWaitIdle` 뒤마다 그 장치의 모든 사본을 `VK_WHOLE_SIZE`로 다시 읽는다(R26의 1). ANGLE은 제출마다 펜스를 확인하므로 프레임마다 한두 번, 앱이 매핑한 메모리 전체가 Hyper-V 소켓을 건너온 뒤 다시 해시된다. guest/mesa 0007(`d9194885`, v0.2.2)은 매핑한 할당만으로 줄였지만, Skia와 ANGLE은 유니폼, 정점, 스테이징 버퍼를 계속 매핑해 두고(수 MiB에서 수십 MiB), v0.2.2에서도 중앙값 795-2284 ms로 나아지지 않았다. 다른 후보는 시기나 단계가 맞지 않는다. 주 모니터 밀도로 시작(`9b7c92e2`)과 96 x 배율(PR #560)은 버퍼 크기와 재시작에 관한 것이고 프레임마다의 시간을 바꾸지 않는다. CPU 업로드(PR #591), 캡션 밝기 표본(PR #555), 장치 복구 확인과 기다림 상한(PR #550)은 호스트 쪽이거나 v0.2.2에만 있는데, 호스트 쪽 단계는 1 ms 안이고 느려짐은 v0.2.1부터다. hwcomposer의 프레임 붙잡기(`b883d6f9`)는 v0.1부터 있고, 위의 `held`는 앱이 그리는 시간만큼이다.

### 고친 것

읽어 오기가 앱이 매핑한 양이 아니라 장치가 쓴 양만큼 들게 했다. 전송 형식은 그대로다.

- 호스트(patches/0020, `dsa_shadow_record.h`): 렌더러가 할당마다 4 KiB 블록별로 게스트 사본이 가진 내용의 해시를 둔다. 플러시로 받은 바이트와 읽어 오기로 보낸 바이트가 그 해시가 된다. 읽어 오기 요청의 범위마다 블록 하나라도 바뀌었거나 모르는 것이 있으면 범위 전체를, 아니면 크기 0을 보낸다. 해시는 보내기 전에 잡으므로 그 사이 장치가 쓴 블록은 다음에 다시 간다. 해제된 할당은 잊는다. 메모리는 4 KiB마다 16바이트다.
- 게스트(guest/mesa 0010, `dsa_shadow_blocks.h`의 `receive`): 할당을 64 KiB 조각으로 나눠 묻는다. 받은 조각은 블록마다, 받은 내용이 이 사본이 마지막으로 주고받은 것과 다를 때만(장치가 바꾼 블록) 받아들인다. 그 밖의 블록은 앱이 마지막 제출 뒤에 쓴 것을 그대로 두고 다음 제출에 보낸다. 예전에는 읽어 오기 뒤 사본 전체를 호스트 것으로 표시해서, 그 사이 앱이 쓴 것이 덮이고 다시 보내지지도 않았다. 일부만 받은 블록은 다음 플러시에 통째로 간다.
- 섞인 버전: 0020이 없는 렌더러는 모든 조각을 보내고 게스트는 그것을 맞게 받는다(예전 비용). 0010이 없는 게스트는 할당 전체를 묻고, 0020 렌더러는 바뀐 것이 없으면 0을 보낸다. 어느 쪽도 스트림이 어긋나지 않는다.
- 추적: 입력 추적 부팅(`androidboot.hardware.dsa_input_trace=1`)에서 읽어 오기 120번마다 `input-trace stage=driver.readback reads= asked_mb_per_read= received_kb_per_read= taken_kb_per_read= ms_per_read=` 줄을 남긴다. `stage=driver.flush`와 짝이다.

FR-4의 프레임 규칙(창은 앱이 그 크기로 그린 프레임과 함께만 바뀌고, 놓은 크기에 정확히 닿는다)은 hwcomposer와 호스트의 것이고 바꾸지 않았다.

### 회귀를 막는 시험

`dsa/graphics/tests/readback_latency_test.cpp`(Graphics test의 "Test the guest transport on the build machine"): 게스트와 호스트의 절반을 드라이버와 디코더가 하는 대로, 바이트를 세는 메모리 안 소켓으로 돌린다. 앱은 2 MiB 할당 8개(16 MiB)를 매핑하고, 프레임마다 32 KiB씩 네 번 쓰며, 펜스가 있는 제출을 두 번 한다. 비용은 센 양으로 모형화한다: 소켓 1 GiB/s, 해시 4 GiB/s. 기계에 따라 흔들리지 않게 하기 위해서다. 크기 변경 하나를 두 프레임으로 치고, 전송이 더하는 몫이 50 ms를 넘으면 실패한다. 예전의 통째 읽어 오기가 같은 모형에서 50 ms를 넘는지도 확인해서, 시험이 그 회귀를 잡을 수 있음을 보인다. 계산상 지금은 약 32 ms(거의 해시), 예전은 약 94 ms(그 가운데 소켓 약 63 ms)다. 실제 그 기계에서 잰 시간도 함께 찍는다. 이 밖에 `fr4_guest_and_host_agree_after_each_fence`, `fr4_an_app_write_before_the_fence_is_not_lost`, `fr4_a_frame_reads_back_only_what_the_device_wrote`, `shadow_record_test.cpp`, `shadow_blocks_test.cpp`의 `receive` 시험이 있다.

### 기대하는 값

프레임마다의 읽어 오기가 매핑한 메모리 전체(수 MiB에서 수십 MiB)에서 장치가 쓴 조각(대개 0)과 조각마다 8바이트로 준다. 남는 드라이버 비용은 v0.1에도 있던 제출마다의 플러시 해시와 렌더러의 해시다. 그래서 앱의 프레임은 v0.1 수준(수 ms에서 20 ms 안팎)으로, 크기 변경은 v0.1의 80 ms 안팎(에이전트 약 25 ms, 앱이 두세 프레임, 표시 1 ms)으로 돌아올 것으로 본다. Google Play처럼 크기 구간을 넘을 때 액티비티를 다시 만드는 앱은 그 다시 만들기 시간(로그로 161-416 ms, 지금의 느린 프레임 포함)이 더해진다. 그것은 앱의 동작이다.

### 확인하지 못한 것

- 고친 뒤의 실제 값 전부. 이 PC에서 빌드하거나 실행하지 않았다. 패치가 고정 리비전에 붙는지는 그 파일들의 사본에서 확인했고(guest/mesa 0001-0010, 호스트 0006, 0011, 0020), 빌드와 C++ 시험은 Graphics test가 처음 돌린다. PC에서는 같은 조건(Google Play 창 하나, 크기 변경 추적 켬)으로 `app.summary waited=`의 중앙값과 95번째, `hwc.summary held=`, `dumpsys gfxinfo`의 중앙값과 "Slow issue draw commands"를 앞뒤로 잰다. 입력 추적 부팅이면 `driver.readback`의 `received_kb_per_read`가 0 가까이인지 본다.
- 실제로 프레임마다 몇 MiB를 다시 읽었는지. 0005 뒤의 읽어 오기에는 추적 줄이 없었다. 이제 위의 줄이 남긴다.
- 렌더러의 해시 비용. 조각마다 호스트가 매핑을 읽어 해시하므로, 매핑이 아주 큰 앱(수백 MiB)에서는 펜스마다 수십 ms가 될 수 있다. 그때는 제출이 없었던 장치의 조각을 건너뛰는 것이 다음 단계다.
- 다른 GPU. 읽어 오는 형식은 HOST_CACHED뿐이므로 렌더러는 캐시되는 메모리만 읽는다. 다른 메모리 형식 구성을 가진 GPU에서는 재 보지 않았다.

## R30. 앱의 툴바가 창 제목 표시줄 아래에 그려진 까닭: 프리폼 창은 상태 표시줄 인셋을 받지 못한다 (FR-22)

**기준.** 소유자 PC(Windows 11, 200% 모니터, v0.2.2, Android 17 `16373615`)에서 FLO(`skplanet.musicmate`, MainActivity 플레이어 화면)의 메뉴와 캐스트 아이콘이 캡션의 앱 아이콘과 이름에 겹치고, 접기 버튼이 닫기 버튼 아래에 놓였다(`.scratch/widget/flo-app.png`). 폰에서는 바르게 보인다. adb로 읽기만 했다(`dumpsys window`, `dumpsys activity top`, `getprop`). 프레임워크 소스는 이미지가 만들어진 커밋(Android 17 `94b4c163`, Android 16 `45034f06`)의 것을 읽었고, Android 16 `services.jar`의 dex는 `.scratch/aosp-inputs`의 target_files에서 꺼내 읽었다.

### 본 것

- 태스크에는 에이전트가 준 인셋 소스 둘이 있다: `type=statusBars frame=[-1048576,507][1048576,565]`, `type=captionBar` 같은 프레임(58 px). 창은 `EDGE_TO_EDGE_ENFORCED`, `fitTypes`가 비어 있다.
- 그런데 앱 프로세스의 `InsetsController` 상태(`dumpsys activity top`)에는 `captionBar` 소스 하나뿐이다. 상태 표시줄 소스가 앱에 닿지 않는다.
- 원인은 `InsetsPolicy.enforceInsetsPolicyForTarget`이다. 떠 있는 창 모드(프리폼, PIP)이면 `WindowInsets.Type.captionBar()`와 IME만 남기고 나머지 소스를 버린다(Android 16과 17 같음). DSA의 태스크는 모두 프리폼이다. 그래서 `getInsets(statusBars())`로 툴바를 미는 앱(FLO와 대부분의 edge-to-edge 앱)은 0을 받아 툴바를 창 맨 위, 캡션 아래에 그린다. `systemBars()`나 `captionBar()`를 쓰는 앱, 그리고 `fitsSystemWindows`로 맞추는 앱은 캡션 바 인셋이 `systemBars()`에 들어가므로 이미 바르다.
- `mForcedConsumingTypes=statusBars navigationBars`, `mForciblyShowingTypes`는 프리폼 창이 있을 때 `InsetsPolicy.updateSystemBars`가 정하는 값이고, 전역 소스 제공자(시스템 UI의 막대)에만 `FLAG_FORCE_CONSUMING`을 붙인다. 태스크의 로컬 소스는 `flags=`가 비어 있어 강제로 소비되지 않는다. 그래서 레거시 `SYSTEM_UI_FLAG`를 쓰는 앱도 폰과 같이 인셋을 받는다(DecorView의 `consumingStatusBar`는 앱이 `LAYOUT_FULLSCREEN` 없이 맞출 때만).
- 높이: 200%(192 DPI)에서 표준 창의 캡션과 위 테두리는 58 px(`AdjustWindowRectExForDpi`)이고, 인셋도 58 px다. 맞다. 131 x 배율 규칙에서 Android는 262 dpi로 그리고 58 px은 35.4 dp다. 배율에 따라 31 px@130 dpi(38.2 dp)에서 139 px@654 dpi(34.0 dp)까지로, dp가 배율마다 조금 다르다(Windows가 캡션 높이를 정수 픽셀로 반올림한다).
- 상태 표시줄 리소스: `status_bar_height_default`와 `status_bar_height_portrait`는 24 dp이고(`status_bar_height`, `_landscape`는 그것을 가리킨다), 큰 화면용으로 `sw1500dp`/`sw1900dp`와 저밀도가 함께 붙은 구성에서 36 dp, 48 dp다. 리소스를 직접 읽는 앱(`getIdentifier("status_bar_height", ...)`)은 24 dp를 받아 캡션보다 11 dp 짧게 민다.
- 앱이 edge-to-edge가 아니면 DecorView가 상태 표시줄 색 뷰를 `systemBars()` 인셋 높이(캡션 바 포함)로 위에 그리므로, 캡션 아래에는 앱의 상태 표시줄 색이 이미 그려진다. 앱이 색을 정하지 않으면 그 자리에 창 배경이 보인다.

### 고친 것

- 이미지(`make-image.py`, `SERVICES_CODE`): `services.jar`의 `enforceInsetsPolicyForTarget`에서 `isFloating` 다음의 `captionBar()` 호출 하나를 `systemBars()`로 바꾼다. 같은 크기의 명령에서 메서드 번호만 바뀐다. 게스트에는 내비게이션 막대도 시스템 UI도 없으니 시스템 막대 소스는 에이전트가 주는 것뿐이다. 바뀐 jar는 저장된 dex를 4바이트에 맞추고(맞지 않으면 system_server가 20 MiB를 메모리로 복사한다), 공개 빌드의 필터(speed-profile), 클래스 로더 문맥, 앱 이미지, 프로필(`services/art-profile`과 `art-profile-extra`, 빌드의 frameworks/base 커밋, `inputs.json`에 고정)로 다시 컴파일한다. Android 16 jar로 바꾸기를 확인했다(`classes3.dex`, 다시 적용하면 바뀌는 것 없음, 정렬 유지).
- 프레임워크 오버레이: `status_bar_height`, `_default`, `_portrait`, `_landscape`를 배율마다의 밀도(130, 164, 196, 228, 262, 294, 328, 360, 392, 458, 524, 590, 654 dpi)에서 그 배율의 제목 표시줄 높이로, 밀도 없는 값은 가장 큰 값(100%의 38.2 dp)으로 둔다. `getDimensionPixelSize`가 그 밀도에서 제목 표시줄의 픽셀과 같게 반올림한다.
- `check-image.py`는 바꾸기가 없거나, dex가 정렬되지 않았거나, 오버레이의 높이가 제목 표시줄과 다른 이미지를 거부한다.

### 확인하지 못한 것

- 실기. 이미지를 빌드하거나 PC에서 실행하지 않았다. Image test가 처음으로 jar를 바꾸고 다시 컴파일한다. PC에서는 FLO 플레이어 화면의 툴바가 캡션 아래에 오는지, `dumpsys activity top`의 앱 `InsetsController`에 `statusBars` 소스가 있는지, `dumpsys window`의 `services.odex`가 쓰이는지(부팅 로그에 `services.jar` dex2oat나 `odex` 거부가 없는지) 본다.
- Android 17 `services.jar`. Android 17의 소스는 같은 꼴이지만, 그 빌드의 dex는 읽어 보지 않았다. 다른 꼴이면 바꾸기가 이미지 빌드를 멈춘다.
- 오버레이 값이 앱에 닿는지. 큰 화면 구성(`sw1500dp` 이상과 저밀도)에서는 프레임워크의 더 구체적인 값(36, 48 dp)이 이길 수 있다. 그때 앱은 캡션보다 더 아래로 민다(가리지는 않는다). 밀도를 지키는 앱은 가장 가까운 밀도의 값을 받아 1-2 px 다를 수 있다.
- 리눅스와 macOS 호스트. 오버레이의 높이는 Windows 제목 표시줄의 것이다. 다른 호스트의 제목 표시줄 높이가 다르면 리소스를 읽는 앱만 몇 px 어긋난다. 인셋은 어느 호스트에서나 그 호스트가 알린 높이다.

## R31. v0.2.3에서도 창 크기 변경이 느린 까닭: 새 크기가 에이전트 스레드에서 접근성 트리 읽기 뒤에 줄을 섰다 (FR-4, FR-18)

**기준.** 소유자 PC(Windows 11, Intel Arc 내장 GPU, 배율이 다른 모니터 셋, v0.2.3)의 진단 묶음 두 개를 읽었다. 하나는 Google Play 창을 1.5초 간격으로 26번 프로그램으로 크기를 바꾼 것(2026-11-11 23:46:38-23:47:25 UTC, task 3), 다른 하나는 FLO 창을 손으로 끌고 최대화한 것(2026-11-12 00:31-00:34 UTC, task 4)이다. 호스트 `dsa-app-window.log`, `dsa-wm.log`, `dsa-hostd.log`와 게스트 `logcat`을 `utc`로 맞췄다. 크기 변경 추적은 요약 줄만 켜져 있었다. 이 조사에서 빌드하거나 실행하지 않았고 설치된 DSA와 바탕 화면은 건드리지 않았다.

### 한 번의 크기 변경을 단계로 나눈 것

Google Play, 1574x1187, 23:46:41.529 요청(`app.summary waited=1487.9`에서 거꾸로 셈).

| 단계 | 근거 | 시각 | 걸린 시간 |
|---|---|---|---|
| 앱 창이 새 크기를 물음 | `app.summary` 43.017 - 1487.9 ms | 41.529 | |
| 라이브 크기가 게스트 창 관리자에 닿음 | system_server `TransitionChain` 줄(에이전트의 창 컨테이너 트랜잭션마다 하나) | 42.906 | 1377 ms |
| 게스트가 새 크기를 보고하고 호스트가 다시 구성 요청을 보냄 | `service.forwarded live=false` | 42.912 | 6 ms |
| 에이전트가 다시 구성 요청을 받고 경계를 읽음 | `agent.summary applied=none bounds=2.8` | 42.916 | 4 ms |
| 앱이 새 크기로 그리고 hwcomposer가 보냄 | `hwc.summary since_bounds=100.5 held=85.4` | 43.012 | 96 ms |
| 렌더러, 창 관리자 텍스처, 앱 창 표시 | `wm.summary create=0.4`, `app.summary resize_buffers=0.0 present=0.1` | 43.017 | 5 ms |

26번 모두 같은 꼴이다. 게스트 쪽(에이전트가 받은 뒤부터 프레임까지)은 85-140 ms이고(`hwc.summary held=` 69-219 ms), R29의 고침(mesa 0010, 호스트 0020) 뒤로 앱의 프레임은 빨라졌다. 나머지 0.1-1.4초는 모두 요청이 게스트 창 관리자에 닿기 전이다. 요청은 1.5초 간격으로 정확히 나갔는데(`waited`에서 거꾸로 센 요청 시각), `service.forwarded`는 1.8-2.4초 간격이다. 호스트의 요청 경로(앱 창, 창 관리자, 요청 스레드, 서비스)에는 기다리는 곳이 없다: 보고는 바로 보내지고, 크기 조절 페이서는 다시 구성 요청마다 풀리며, 서비스의 `took=`는 0.0-0.1 ms다. FLO의 최대화(00:33:12.455 요청)도 라이브 크기가 게스트에 닿기까지 660 ms, 앱이 2880x2876을 처음 그리는 데 1162 ms(`HWUI: Davey! duration=1110ms`, `Skipped 49 frames`)였다.

### 까닭

에이전트는 호스트의 요청, 태스크 읽기, 접근성 트리 내보내기를 모두 스케줄러 스레드 하나에서 차례로 한다. 두 세션 모두 호스트의 UI Automation 클라이언트가 창을 읽고 있었다(`task 3: a UI Automation client reads the window`, `a host accessibility client watches task 3; the accessibility service is on`). 소유자 PC에는 늘 그런 클라이언트가 있다(세션마다 모든 task에 watch가 걸렸다). 트리 읽기는 창마다, 그리고 캐시에 없는 노드마다 앱으로 가는 바인더 호출이고, 앱은 UI 스레드가 비었을 때 답한다. 크기를 바꾼 직후의 앱은 다시 배치하고(Google Play는 다시 구성 때마다 액티비티를 다시 만든다) 그동안 노드가 최대 2000개인 트리를 읽으면 1초 이상 걸릴 수 있다. 바뀐 화면은 250 ms마다 다시 읽힌다. 그 사이 도착한 ResizeTask는 스케줄러 줄 뒤에서 기다렸다. 같은 기다림이 FLO에서 손으로 끈 크기가 2초 안에 오지 않은 것(`no 1028x1004 frame came in the 2052 ms`)도 설명한다. CI의 Graphics test 크기 변경 시험(R29, `readback_latency_test.cpp`)은 드라이버의 전송만 재고, 이미지 부팅 검사에는 크기를 바꾸는 검사도, 접근성 클라이언트도 없었다. 그래서 CI는 이 경우를 만들지 못했다.

에이전트 스레드가 실제로 무엇에 막혔는지는 로그로 확인하지 못했다(그 스레드는 막힌 동안 아무것도 남기지 않는다). 위의 결론은 시각과 코드에서 끌어낸 것이다. 그래서 이번에 아래의 줄들을 더했다.

### 고친 것

- 에이전트: ResizeTask와 SetTaskDensity는 바인더 스레드에서 따로 줄을 세우고 스케줄러의 맨 앞에서(`postFirst`, `Handler.postAtFrontOfQueue`) 함께 도착한 것끼리 순서대로 처리한 뒤 태스크를 바로 한 번 읽는다. 밀도와 그 크기는 여전히 한 번의 변경으로 간다.
- 에이전트: 접근성 트리의 노드는 `dsa-accessibility` 스레드에서 읽고, ID를 매기고 바뀐 것을 보내는 일만 스케줄러 스레드에서 한다. 한 task의 트리는 한 번에 하나만 읽고, 읽는 동안 바뀐 것은 끝난 뒤 다시 읽는다.
- 추적: `agent.summary`에 `queued=`(요청이 에이전트 스레드를 기다린 시간)를 더하고, 같은 크기를 다시 받으면(라이브 다음의 다시 구성) 처음 받은 시각에서 잰다. `service.forwarded live=false` 요약에 `since_live=`(같은 크기의 라이브 요청이 나간 뒤 지난 시간)를 더했다. 에이전트의 각 스레드는 한 일이 250 ms를 넘으면 그 일의 클래스 이름과 함께 경고를 남긴다(10초에 한 줄).
- 최대화: Windows는 최대화 크기를 주 모니터 기준으로 주고, 그 값이 주 모니터 크기 이상일 때만 창의 모니터에 맞춘다. 앱 창은 게스트가 그릴 수 있는 가장 큰 크기로 줄여 주므로(2880x2880, 창 배율로 1803x1800), 주 모니터보다 작은 모니터(2048x1152)에서는 창이 화면 아래로 넘쳐 최대화됐다. 이제 `WM_GETMINMAXINFO`가 창 자신의 모니터 작업 영역으로 줄인다(`maximized_outer`).
- 메모리: 렌더러는 디스플레이마다 텍스처 핸들을 4개까지 쥐고 있었는데, Windows 창 관리자는 디스플레이마다 텍스처를 하나만 쓰고 창이 그것보다 커질 때만 새로 준다. 그래서 크기 구간이 바뀔 때마다 앞 크기의 텍스처가 렌더러에서 살아 있었다(이 측정에서 약 21 MiB, 디스플레이마다 최대 3개). 이제 Windows 렌더러는 새 텍스처를 연 뒤 앞의 것을 바로 닫는다. 렌더러 전용 메모리가 412에서 630 MiB로 는 것의 나머지(약 100-150 MiB)는 Vulkan 할당 수(최대 약 63 MiB 증가)로 설명되지 않고, 창을 닫고 쉬면 350 MiB로 돌아왔다. 붙잡혀 있지만 새지는 않는다. gfxstream의 렌더 스레드별 스트림과 디코드 버퍼가 가장 큰 전송만큼 자라고 줄지 않는다는 것이 남은 의심이다(이 작업 트리에 gfxstream 소스가 없어 확인하지 못했다). VM 상주 메모리와 게스트 사용량의 480 MiB 차이는 게스트 값이 크기 변경 전(51초 전)의 것이라 성립하지 않는다.
- CI: 이미지 부팅 검사에 "Resize a real app's window on the booted image"(`dsa/host/platform/linux/tests/resize.rs`)를 더했다. 소프트웨어 Vulkan에서 설정 앱을 열고 호스트 접근성 클라이언트가 지켜보는 채로, 크기 구간을 가로지르는 8가지 크기를 두 번씩 1.5초 간격으로 창 관리자가 하듯(라이브, 보고되면 다시 구성) 준다. 게스트가 새 크기를 보고하기까지(호스트 시계) 95번째 백분위 150 ms, `queued=` 50 ms, 프레임까지 1000 ms를 넘으면 실패하고, 값은 작업 요약에 남는다.

### 확인하지 못한 것

- 고친 뒤의 실제 값 전부. 빌드하거나 PC에서 실행하지 않았다. PC에서는 같은 조건(Google Play, 1.5초 간격 26번, 크기 변경 추적 켬)으로 `app.summary waited=` 중앙값과 95번째, `agent.summary queued=`, `service.forwarded since_live=`, 에이전트의 `on one piece of work` 경고를 본다. 기대하는 값은 `queued=` 수 ms, 전체는 게스트 쪽 85-140 ms에 호스트 몇 ms다.
- 에이전트 스레드를 막은 것이 접근성 읽기 하나뿐인지. 다른 일이 막았다면 새 경고 줄이 그 클래스 이름을 남긴다. 크기 요청은 이제 줄 맨 앞으로 가므로, 지금 돌고 있는 일 하나만큼만 기다린다.
- FLO가 2880x2876을 처음 그리는 1.1초. 앱의 다시 배치와 큰 첫 프레임이며 이번에 고치지 않았다.
- CI 검사는 Google Play가 아니라 설정 앱으로 한다. 프로젝트는 Google Play를 싣지 않고, CI의 작은 Google 앱 묶음은 서명되지 않아 설치되지 않는다. 설정 앱의 트리는 Google Play보다 작아서, 고치기 전의 코드였어도 이 검사가 PC만큼 느려지지 않았을 수 있다.
- 최대화의 실기 확인. 다중 모니터 꼴은 단위 시험으로, 작업 영역을 채우는 최대화와 복원은 Windows 창 시험(`task_windows.rs`)으로 확인하는데, CI의 Windows 러너는 모니터가 하나다.

## R32. GPU 리셋에 YouTube가 끝난 까닭: 렌더러가 장치를 다시 만드는 13.4초 동안 게스트 호출이 모두 기다렸다 (NFR-5)

**기준.** 소유자 PC(Windows 11, Intel Arc 내장 GPU, 200%와 125% 모니터, v0.2.3)의 `%LOCALAPPDATA%\DSA\logs\dsa-wm.log`(2026-11-09 19:37 UTC와 2026-11-12 00:50 UTC의 리셋)와 같은 시각의 Windows 이벤트 로그를 읽었다. PR #654가 SurfaceFlinger의 복구와 창 프로그램의 다시 시작을 고친 뒤 남은 세 가지를 살폈다.

### 시각

| 시각(UTC, 2026-11-12) | 줄 |
|---|---|
| 00:50:32.899 | task 11, 1536x1536 |
| 00:50:36.930 | 최대화, 텍스처 2880x2048(프레임 2880x1800) |
| 00:50:38.461 | 1536x1536으로 돌아옴 |
| 00:50:38.469 | 그 크기의 복사가 `VK_ERROR_DEVICE_LOST` |
| 00:50:38.470 | 렌더러: 장치를 잃었다, 새로 만든다 |
| 00:50:44.831 | 렌더러 메모리: GPU 전용 0 MiB, 0개(ColorBuffer를 모두 놓았고 아직 하나도 만들지 않았다) |
| 00:50:51.875 | 렌더러: 새 장치, ColorBuffer 34개 중 34개 |
| 00:50:51.901 | 창 관리자: 자기 Direct3D 장치를 새로 만듦(0x887a0007) |
| 00:50:52.894부터 | 게스트 장치들이 `VK_ERROR_DEVICE_LOST`를 받기 시작 |

11-09에는 같은 구간이 23.8초(19:37:47.052-19:38:10.881)였다. `C:\Windows\LiveKernelReports\WATCHDOG`의 수정 시각은 09:50(KST)이고 덤프 파일은 남아 있지 않다.

### 까닭

- 13.4초 내내 렌더러는 `recoverIfLost()` 안에서 장치 잠금과 `mMutex`를 쥐고 있었다(패치 0015). ColorBuffer를 만지는 게스트 호출(만들기, 읽기, 쓰기, 레이아웃, 가져오기)은 모두 그 잠금을 기다렸고, 게스트 장치의 손실 보고도 장치가 돌아온 뒤에야 나왔다(00:50:52.894). 입력에 5초 넘게 답하지 못한 YouTube를 Android가 ANR로 끝냈다.
- 그 시간의 대부분은 GPU가 리셋에서 돌아오기를 기다린 것으로 보인다. 6.3초 시점에 낡은 객체는 이미 다 풀렸고 새 것은 하나도 없었으며, 창 관리자의 Direct3D 장치도 렌더러보다 26 ms 늦게서야 만들어졌다. 남은 후보는 잃은 장치의 `vkDestroyDevice`와 새 `vkCreateDevice`이고, 둘 다 리셋(라이브 커널 덤프 쓰기 포함)이 끝날 때까지 막힌다. 단계별 시간은 새 로그 줄이 나눠 보여 준다.
- 그 밖에 잠금을 쥔 채 기다리는 곳: 의심 장치 검사의 `vkQueueWaitIdle`(끝없음), ColorBuffer 읽기의 5초 다음 10초, 다른 복사의 5초.
- 창 관리자는 렌더러가 다른 프로세스(`dsa-gfx`)일 때 장치 세대를 늘 0으로 읽었다(`RendererClient`에 `device_generation`이 없었다). 그래서 리셋을 자기 Direct3D 장치가 실패할 때에야 알았다.
- 리셋 자체의 원인은 확정하지 못했다. 장치가 2초 넘게 응답하지 않은 일(TDR)이 최대화 직전부터 시작됐다(감지에 2초가 걸리므로 늦어도 36.47초). 11-09와 11-08, 11-10의 리셋도 창 크기가 바뀌거나 Play 스토어가 열릴 때였다. DSA가 그 크기에서 내는 GPU 일을 살폈다.
  - 창 텍스처로의 복사(`dsa_gfx_display.cpp`): 2880x1800 블릿 하나. 내장 GPU의 대역폭으로 1 ms 안팎이다.
  - ColorBuffer 읽기와 쓰기(`readColorBufferToBytes`, `updateColorBufferFromBytes`, 0019의 YUV 올리기): 이미지 전체를 복사 하나로. 2880x2048 RGBA는 23.6 MB다.
  - QSRI(`on_vkQueueSignalReleaseImageANDROID`): 게스트가 준 세마포어를 GPU에서 기다린다. 같은 큐에서 게스트가 신호하는 세마포어이며, WDDM에서 신호되지 않은 동기 객체를 기다리는 큐는 엔진이 아니라 스케줄러에서 멈추므로 TDR을 일으키지 않는다. 게스트 Vulkan만 쓰는 DSA에서는 스테이징 복사가 없는 경로(`mUseVulkanNativeImage`)를 탄다.
  - 호스트 0020과 mesa 0009, 0010: CPU와 스트림 쪽 일이며 GPU 일을 내지 않는다. mesa 0002, 0006의 되읽기는 게스트 큐의 `vkQueueWaitIdle`(CPU 대기)이다.
  - 어느 것도 2초 가까이 걸릴 크기가 아니다. 남는 후보는 게스트 앱과 SurfaceFlinger가 그 크기에서 처음 그리는 일(호스트에서는 게스트 장치의 일)과 드라이버다. 확인하려면 리셋 때의 라이브 덤프나 GPUView 추적이 필요하다.

### 고친 것

- 패치 0021: 잃은 장치는 렌더러 자신의 스레드에서 다시 만든다(`dsa_device_remake.h`). 그동안 장치가 필요한 호출은 곧바로 실패한다(게스트는 `VK_ERROR_DEVICE_LOST`나 실패한 ColorBuffer 호출을 받는다). 잃은 장치를 부수고 새 장치를 만드는 일은 잠금 없이 하고, 아직 만들 수 없으면 50 ms부터 1초까지 간격을 늘려 다시 해 본다. ColorBuffer는 하나씩 잠금을 따로 잡아 다시 만든다. 잠금 안의 GPU 대기는 모두 50 ms 조각으로 3초까지만 기다리고, 장치를 잃은 것이 알려지면 곧바로 그친다. 의심 장치 검사는 빈 제출의 펜스를 100 ms까지만 기다린다.
- 렌더러 프로세스는 손실과 세대 수를 50 ms마다 읽어 바뀌면 `DeviceState`(renderer.proto)로 보낸다. 손실 수는 장치를 잃은 것을 안 순간 오른다. 창 관리자는 이를 GPU 리셋으로 받아(500 ms 주기) 창을 지키고 자기 장치를 살핀다.
- 창 텍스처로의 복사(`dsa_gfx_display.cpp`)와 ColorBuffer 읽기, 쓰기, 버퍼 복사(패치 0022)는 2 Mpixel(버퍼는 8 MiB)을 넘지 않는 띠로 나누어 띠마다 따로 제출하고 기다린다(`dsa_copy_bands.h`). 2880x1800은 세 개다.

### 확인하지 못한 것

- 빌드, C++ 시험, 실기. 이 PC에서 빌드하거나 실행하지 않았다. CI의 Graphics test가 패치가 붙는지와 시험을 처음 돌린다.
- GPU 리셋 뒤 게스트 호출이 실제로 곧바로 실패하는지와 새 로그 줄의 단계별 시간. PC에서 같은 조건(YouTube 창 최대화, 또는 `dsa_gfx_simulate_device_loss`)으로 본다.
- 리셋의 원인. 위의 살핌으로는 DSA의 GPU 일에서 찾지 못했다.
- 손으로 쓴 생성 코드. 이 PC에는 `protoc`이 없어 `dsa.renderer.v1.rs`와 해시를 생성기와 같은 규칙으로 직접 썼다(해시는 `schema` 크레이트의 정규화를 그대로 옮겨 셈했고, 고치기 전 정의로 기존 해시가 나오는 것을 확인했다). CI의 생성 코드 검사가 다르다고 하면 Protocol sync로 다시 만든다.

## R33. v0.1.9와 develop의 직접 비교: 창 크기 변경과 메모리 (FR-4, NFR-1, NFR-2)

**기준.** v0.1.9(`f1286665`)와 develop(`72851f35`, PR #662)를 git으로만 비교했다(`log`, `diff`, `show`, `merge-base`). 빌드하거나 실행하지 않았고 설치된 DSA와 바탕 화면은 건드리지 않았다. 숫자는 R5, R26, R29, R31의 실측과 커밋 메시지에서 옮겼다. 릴리스 커밋: v0.1.10 `d2aefc03`, v0.2.0 `02aa4dd4`, v0.2.1 `78b15555`, v0.2.2 `148adc49`, v0.2.3 `091c0238`.

### 바로잡을 것: 느려진 시점은 v0.2.0이다

R26과 R29는 guest/mesa 0005(`94262816`)가 v0.2.0에 없다고 적었지만, `git merge-base --is-ancestor 94262816 02aa4dd4`로 보면 v0.2.0에 들어 있다(PR #525 앞의 develop). v0.1.10에는 없다. 소유자의 "v0.1.x는 빨랐고 v0.2.x부터 느리다"와 맞는다. v0.2.0을 쓰는 동안 크기 변경 기록이 없었을 뿐이다(R29). v0.1.10과 v0.2.0 사이에 크기 변경 경로에 들어온 것은 셋이다: guest/mesa 0002-0005(PR #459, #469), 시스템 배율 방식(`cc64e0cd`, PR #528), TSF(PR #494, 크기 변경 경로 밖).

### 크기 변경 경로에서 달라진 것 (지연을 더할 수 있는 순서)

| 순위 | 차이 | 들어온 곳 | 근거와 크기 |
|---|---|---|---|
| 1 | 앱이 펜스가 신호된 것을 볼 때마다 게스트 드라이버가 호스트 가시 메모리를 다시 읽는다 | mesa 0005 (v0.2.0), 0007 (v0.2.2), 0010과 호스트 0020 (v0.2.3) | R29: 앱 프레임 중앙값 150 ms, 크기 한 번 718 ms(v0.2.2). 0010/0020 뒤 게스트 쪽 85-140 ms(R31). v0.1.9의 전체는 54-80 ms. 남은 비용은 펜스마다의 동기 왕복 하나와, 렌더러가 매핑된 할당 전체를 4 KiB마다 해시하는 일이다. 해시는 모든 렌더 스레드가 함께 쓰는 잠금 하나(`dsa_shadow_record.h`의 `mutex_`) 안에서 한다 |
| 2 | 크기 요청이 에이전트 스레드에서 접근성 트리 읽기 뒤에 줄을 섰다 | 접근성 내보내기는 v0.1.9 전부터(`c0bcc66a`, PR #165) | R31: 0.1-1.4초. v0.1.9에도 같은 줄이 있었다. 앱의 UI 스레드가 1번 때문에 늦게 비면서 트리 읽기가 길어진 것으로 본다(추론). PR #653이 고쳤고 실기에서 재지 않았다 |
| 3 | 화면 주사율이 가장 빠른 모니터를 따른다(60-240 Hz) | `8d75c724`, `22d212be` (PR #451, v0.1.10) | v0.1.10은 빨랐으므로 혼자서는 원인이 아니다. 프레임마다 1번의 비용이 들므로 초당 그 비용이 2-4배가 된다(추론) |
| 4 | 시스템 배율 방식에서 창 크기와 태스크 크기의 반올림 왕복이 1 px 어긋난다 | `cc64e0cd` (PR #528, v0.2.0) | 요청한 크기의 프레임이 창 크기로 세지지 않았다. 창은 끈 크기에서 1 px 다른 크기를 받고, 지연 측정은 그 기다림을 닫지 못해 표본을 잃고 프레임이 왔는데도 "no WxH frame came in 2009 ms"를 남겼다. 이번에 고쳤다(아래) |
| 5 | 밀도가 160 x 배율에서 131 x 배율로 | PR #560, #623 (v0.2.3) | 같은 픽셀의 창이 dp로 약 1.22배 넓다. 앱이 그리는 내용이 늘고 크기 구간 경계가 다른 곳에 온다. 소유자가 정한 규칙이다 |
| 6 | hwcomposer가 CPU가 쓴 층(영상, 카메라)을 올린다 | `faaba031` (PR #591, v0.2.2) | SurfaceFlinger 스레드가 `TaskComposer::mMutex`를 쥐고 층의 펜스를 최대 3초 기다린다. 그런 층이 있을 때만 |
| 7 | 태스크 읽기마다 `getActivityInfo` 바인더 호출 | PR #528, #560, #637 | 태스크마다 한두 번, 수 ms 이하 |

바뀌지 않은 것: 호스트의 `FrameFollow`, 크기 조절 페이서(150 ms), `STUCK` 2초, `SETTLE` 2초, `CLAIM_WAIT` 100 ms, `DwmFlush`. 드래그 단계는 모두 라이브 `Resize`이고 끝에 한 번만 다시 구성한다. 드래그 중에 `SetTaskDensity`를 보내지 않는다. 에이전트의 `resizeTaskLive`와 hwcomposer의 정착 시한(500 ms, 2000 ms, 512 단계)도 같다. Android 판(17 `16373615`가 기본)과 렌더링 경로(ANGLE, 게스트 Vulkan)도 같다.

80 ms가 0.5-2초가 된 것은 1과 2가 겹친 것으로 설명된다. 1은 앱의 한 프레임을 수십에서 수백 ms로 늘렸고, 그동안 UI 스레드가 늦게 비어 2의 트리 읽기가 길어졌으며, 크기 요청은 그 뒤에서 기다렸다. 3은 1의 비용을 초마다 늘렸다. 4는 실제 지연보다 로그의 "프레임이 오지 않았다"를 만들었다. v0.2.3의 R31 측정은 1의 고침 뒤이고 2의 고침 앞이다.

### 메모리에서 달라진 것

| 차이 | 들어온 곳 | 비용 |
|---|---|---|
| 창 버퍼의 ColorBuffer를 앱 프로세스가 끝날 때까지 놓지 않았다 | mesa 0002-0005 이후 드러남, 고침 mesa 0009 (PR #621, v0.2.3) | 렌더러 GPU 할당 v0.1.9 66-111 MiB에서 v0.2.1 567-931 MiB, 최대 1731 MiB(R26). 내장 GPU에서는 호스트 RAM이다. 고친 뒤는 재지 않았다 |
| 게스트가 호스트 가시 메모리의 사본을 0으로 채워 상주시켰다 | patches/0003부터, 0005로 커짐, 고침 0007 (PR #558, v0.2.2) | 재지 않았다 |
| Google Play가 더하는 것 | v0.1.9에도 있던 선택 기능 | 게스트 사용 +560-1010 MiB, PSS +400 MiB, 캐시 +290-650 MiB(R26). 줄이는 변경(PR #572-#578, #576)은 재지 않았다 |
| 페이지 캐시 다듬기의 바닥이 되읽힌 만큼 오른다(최대 1 GiB) | `06e9b75e` (PR #621, v0.2.3) | 재지 않았다. 바닥은 되읽히지 않은 다듬기마다 64 MiB씩만 내려가고 앱을 닫아야 256 MiB로 돌아간다 |
| VM 시작 크기 3072에서 2048 MiB, 늘이기 재시도 | PR #633, #562, #564 | struct page -16 MiB. 늘리는 기준(가용 < max(1/4, 768 MiB))은 같아서 Google Play가 있으면 곧 3 GiB로 큰다 |
| 커널: zram 재압축, 쓰지 않는 파일 시스템 빼기, 파일 기반 erofs | PR #622, #573 | 추정 -30에서 -40 MiB, -3 MiB |
| 이미지: 예제 HAL 13개와 얼굴·지문 HAL, TeleService 빼기, 캐시 프로세스 8 | PR #622, #633, #572 | PSS -16.3 MiB, -8.5 MiB. 상한 8은 v0.1.9의 Android 17에서 적용되지 않았다(1024) |
| 앱 창 프로그램이 TSF 클라이언트가 됨 | PR #494 (v0.2.0) | 앱 창 38 MiB(R8)에서 33-71 MiB. TSF의 몫은 재지 않았다 |
| 줄지 않는 버퍼: 게스트 `HvSocketStream`의 버퍼, gfxstream 렌더 스레드의 읽기·쓰기 버퍼, mesa 0008과 hwcomposer의 스테이징 | patch 0001(전부터), 큰 전송은 0005, 0007, PR #591부터 | 스레드마다 가장 큰 전송만큼 자라고 줄지 않는다. 렌더러의 private 814와 상주 598 MiB 차이(R26)의 후보다. 재지 않았다 |

v0.1.9 때도 렌더러는 따로 된 프로세스(`dsa-gfx`)였고, 앱 창 프로그램은 앱마다 하나였다. 이 둘은 늘어난 까닭이 아니다. 가장 큰 몫은 Google Play와 렌더러의 GPU 할당이고, 렌더러 쪽은 v0.2.3의 고침(mesa 0009, 홈 액티비티 1x1, 층 없는 태스크의 버퍼 놓기)이 실기에서 재지지 않았다.

### 고친 것

시스템 배율 방식의 반올림(위 4): 창 크기나 마지막으로 요청한 크기가 바뀐 태스크 크기의 프레임은 그 창 크기로 센다(`window_size_of`). 다른 프레임은 전처럼 배율로 바꾼 크기다. Windows의 `present.rs`와 core의 `WindowSizing`(게스트 보고, 정착 시한)에 적용했다. 시험: `fr4_a_scaled_frame_of_the_asked_size_fills_exactly_the_size_dragged_to`. Linux 창 관리자(`toplevel.rs`의 `frame_in_window`, `wayland/gpu.rs`, `wayland/window.rs`)도 같게 했다(`fr4_a_scaled_frame_of_the_proposed_size_fills_exactly_that_size`). macOS는 층의 배율로 그리고 창 크기를 되돌려 셈하지 않으므로 해당하지 않는다.

### 확인하지 못한 것

- 모든 값. PC에서 같은 조건(배율이 다른 모니터, Google Play, 크기 변경 추적 켬)으로 `app.summary waited=`, `agent.summary queued=`, "no WxH frame came" 줄의 수를 PR #653과 이 고침 앞뒤로 재야 한다.
- 1의 남은 비용 가운데 해시가 차지하는 몫. 입력 추적 부팅의 `driver.readback ms_per_read`가 그것을 보인다.
- Linux 창 관리자의 `wayland` 모듈은 Linux에서만 컴파일되므로 이 PC의 컴파일 확인에 들지 않았다. CI의 Linux 검사가 처음 컴파일한다.

## R34. Play의 일회성 프로세스가 캐시로 계속 남은 까닭: 캐시 상한의 절반은 빈 프로세스 몫이고 나이 정리는 1000시간이다 (NFR-1, NFR-2)

**기준.** 소유자 PC의 v0.2.3 진단 묶음(2026-11-12 14:04 UTC, FLO 창 표시, APKPure 백그라운드, 게스트 가용 869 MiB로 메모리 압박 없음)의 `android/dumpsys.txt`(`dumpsys activity processes`, `dumpsys meminfo`), `android/logcat.txt`, `host/android-console.log`를 읽었다. 프레임워크 동작은 AOSP `frameworks/base` main의 `ActivityManagerConstants.java`, `OomAdjuster.java`, `ProcessList.java`, `ActivityManagerService.java`로 확인했다.

### 남은 프로세스

| 프로세스 | 시작(UTC) | 까닭 | 상태 | PSS |
|---|---|---|---|---|
| com.android.vending | 14:01:34 | `PhoneskyJobServiceMain`(Play 작업) | CEM, adj 915 | 107.1 MiB |
| com.google.android.gms.unstable | 14:04:00 | `DroidGuardService`(Play가 묶음) | CEM, adj 905, 동결됨 | 68.2 MiB |
| com.android.vending:background | 13:47:55 | `BackgroundProcessEndpointService` | CEM, adj 905 | 40.1 MiB |
| com.android.settings | 13:48:30 | `BatteryUsageBroadcastReceiver` | CEM, adj 905 | 32.0 MiB |

넷의 PSS 합은 247.4 MiB(`Cached` 253,342K)다. 오래 사는 Google 프로세스는 `com.google.android.gms`(BFGS, adj 100, 시스템이 묶음) 하나다. vending UID는 `bg:+2m59s idle`이었다.

### 상한이 듣지 않은 까닭

- 상한 8은 적용됐다. 잠금 해제(12:58:33) 뒤 10분 동안은 `OomAdjuster: Not killing cached processes`가 찍히고(`no_kill_cached_processes_post_boot_completed_duration_millis` 기본 600000), 13:08:39에 `empty #5`부터 `empty #14`까지 열 개가 끝났다.
- 그러나 `updateAndTrimProcessLSP`는 빈 프로세스를 `CUR_MAX_EMPTY_PROCESSES = 8 / 2 = 4`개까지 남긴다. 넷 모두 빈 프로세스(CEM)이고 수가 정확히 4라서 다섯째가 생기기 전에는 아무것도 끝나지 않는다.
- 나이로 정리하는 길은 `CUR_TRIM_EMPTY_PROCESSES`(2)를 넘는 빈 프로세스가 `max_empty_time_millis`보다 오래 쉬었을 때인데, 그 기본값이 `1000L * 60 * 60 * 1000`, 1000시간이다.
- 에이전트의 `activity kill-all`은 태스크가 하나도 없이 화면이 꺼질 때와 호스트가 메모리가 부족하다고 할 때만 돈다. FLO 창이 떠 있었고 호스트도 부족하지 않았다.

### 고친 것

에이전트(`memory/CachedProcesses.kt`)가 15초마다 프로세스 목록을 보고, 캐시 상태로 30초 머문 프로세스 가운데 활동이 없고, 패키지에 태스크와 포그라운드 서비스가 없는 것을 끝낸다. gms 본체(`com.google.android.gms`, `.persistent`, `com.google.process.gapps`), system, persistent, 에이전트는 끝내지 않는다. 끝낸 뒤 곧 돌아오는 프로세스는 다음에 두 배 오래(8분까지) 기다린다.

끝내는 방법은 `ActivityManager.killBackgroundProcesses`다. 다른 방법을 견줬다.

- `forceStopPackage`: 작업, 알람, 알림을 지우고 패키지를 멈춤 상태로 만든다. gms에 쓰면 FCM이 끊긴다. 쓰지 않는다.
- 프로세스 하나를 끝내는 `killPids`, `killApplicationProcess`, `killProcessesBelowForeground`: system UID만 부를 수 있다.
- `killProcessesWhenImperceptible`(FORCE_STOP_PACKAGES): 기기가 유휴(Doze)에 들어갈 때만 끝내므로 창이 열린 동안은 듣지 않는다.
- `killBackgroundProcesses`: 패키지 상태, 작업, 알람을 그대로 두고 점수 500 이상의 프로세스만 끝낸다. 작업 스케줄러와 gms의 푸시가 필요할 때 앱을 다시 띄운다. 다만 패키지 단위이고 그 패키지의 코드를 불러온 다른 프로세스(`packageDependencies`, 예: WebView를 쓰는 최소화된 앱)도 끝낸다. 그래서 끝내기 전에 `dumpsys activity processes`의 기록을 읽어, 그 호출이 닿을 프로세스(여유를 두어 점수 250 이상)가 모두 이 정책이 어차피 끝낼 것일 때만 부른다.

결정을 `dsa-channeld`가 아니라 에이전트에 둔 까닭: 프레임워크를 거쳐 끝낼 수 있는 것은 KILL_ALL_BACKGROUND_PROCESSES를 가진 에이전트이고, 채널 데몬은 lmkd처럼 신호를 보내는 수밖에 없어 활동 관리자의 기록을 건너뛴다. 태스크 창 목록도 에이전트에 있다.

### 기대하는 절감

- PSS로 247.4 MiB(위 표). PSS는 zram에 들어간 몫을 압축 전 크기로 센다.
- 실제 비용: 채널 데몬의 마지막 pageout 줄(vending 상주 익명 17, 스왑 58 MiB; vending:background 16, 45; gms.unstable 15, 42)과 측정한 압축률 3.76:1(zram 571,232K를 152,112K에)로 셈하면 vending 약 64 MiB(PSS 107에서 58을 빼고 58/3.76을 더함), gms.unstable 약 37 MiB, vending:background 16-29 MiB, Settings 32 MiB 이하로, 합 약 150-160 MiB다. 소유자의 `dsa memory` 수치(62, 29, 110, 33)로는 234 MiB다.
- Google Play 몫은 gms 본체(38 MiB)와 그것이 묶은 서비스만 남아 100 MiB 아래로 내려간다. 끝난 프로세스의 익명 메모리와 zram은 바로 풀려 빈 페이지 보고로 호스트에 돌아가고, 파일 페이지는 페이지 캐시로 남았다가 다음 회수 때 돌아간다.

### 확인하지 못한 것

- Kotlin 빌드와 시험, 실기. 이 PC에서 빌드하거나 실행하지 않았다.
- 실제 기기에서 `processState`, `flags` 숨은 필드를 읽는지, `dumpsys activity processes`를 에이전트가 읽는지(DUMP, platform_app의 파이프를 system_server가 쓰는 정책은 이미 있다), 끝낸 줄과 절감량.
- Play 작업이 끝난 프로세스를 얼마나 자주 다시 띄우는지(다시 띄우는 CPU 비용).

## R35. 앱 창 하나에서 게스트의 "unaccounted" 215 MiB와 클라이언트 타깃 (NFR-1)

**기준.** v0.2.3, Android 17 `16373615-14` 이미지, 디스플레이 2880x2880, FLO 창 하나와 위젯 하나, Google Play 있음. 소유자가 모은 `logs-mem-now.zip`(dumpsys meminfo, dumpsys SurfaceFlinger, logcat 12:58-14:04)과 `mem-now.json`(`dsa memory`의 값)만 읽었다. AOSP frameworks/native `ae266dcb`의 파일과 Linux v6.18의 `hv_balloon.c`, `hyperv_transport.c`, `netvsc_drv.c`를 받아 읽었다. 빌드하거나 실행하지 않았다.

### 클라이언트 타깃이 놓이지 않은 까닭

dumpsys가 주 디스플레이의 표면을 `LegacyFramebufferSurface`로 적는다. Android 17의 SurfaceFlinger는 `wb_framebuffersurface2` 플래그로 `FramebufferSurface`와 `LegacyFramebufferSurface` 가운데 하나를 고르고(`SurfaceFlinger.cpp`의 `processDisplayAdded`), 이 빌드는 플래그가 꺼져 있어 늘 레거시 쪽이다. frameworks/native 0004는 `FramebufferSurface`에만 놓기를 넣었으므로 한 번도 돌지 않았다. 그래서 클라이언트 합성이 없는데(`usesClientComposition=false`, 모든 층 DEVICE) 2880x2880 버퍼 둘(32411 KiB씩)이 남았고, "its buffers are freed" 줄이 logcat에 없었다. Android 16의 `FramebufferSurface`는 레거시와 같은 ConsumerBase 클래스여서 0004가 그대로 듣는다.

### 게스트 RAM이 아닌 것: gralloc 버퍼

meminfo의 DMA-BUF 109,836K는 minigbm이 vkms에서 만든 dumb 버퍼다. vkms의 GEM은 shmem이고 페이지는 처음 쓸 때 생긴다. 게스트에서 그 페이지를 쓰는 것은 CPU가 쓰거나 읽는 버퍼뿐이고(렌더링은 호스트 ColorBuffer로 간다), 같은 때 Shmem 전체가 24,428K다. 그러므로 gralloc 버퍼가 차지하는 게스트 RAM은 많아야 24 MiB이고 그것도 "page cache"에 들어간다. "unaccounted"에는 들지 않는다. 클라이언트 타깃 63 MiB와 FLO의 버퍼 22 MiB는 렌더러 프로세스의 ColorBuffer(호스트 메모리)다.

FLO의 BLAST 버퍼 5개: `VRI[MainActivity]#1`의 4개는 HWUI가 창마다 잡는 수(꺼내지 않는 하나 더하기 셋)다. `#29`의 1개는 같은 창 이름의 두 번째 창(액티비티에 붙은 대화 상자, SurfaceFlinger 층 `#472`가 `#96`을 다 덮는다)이다. 닫힌 태스크의 버퍼는 목록에 없다. 위젯이 보이는 동안의 `ImageReader-663x278` 둘과 `VRI[]#3` 넷(합 5.3 MiB)은 위젯이 쓰는 것이다.

### "unaccounted"를 이루는 것 (추정)

`unaccounted_kb`는 MemTotal - MemFree에서 Cached, Buffers, AnonPages, SReclaimable, SUnreclaim, KernelStack, PageTables, VmallocUsed, Percpu, Hugetlb, zram 사용량을 뺀 값이다(`memory.rs`). `mem-now.json`에서 196,572K, 같은 VM이 2048 MiB이던 때(`idle.txt`) 61 MiB다.

| 후보 | 크기 | 근거 |
|---|---|---|
| 핫 애드된 메모리의 struct page | 약 28 MiB | 온라인 3840 MiB 가운데 부팅 뒤 늘어난 1792 MiB, 4 KiB마다 64바이트. 부팅 때의 몫은 MemTotal 밖이다 |
| VMBus 링 버퍼 | 수 MiB | hv_sock 연결마다 최소 24 KiB씩 두 방향(`RINGBUFFER_HVS_*`, gfxstream은 버퍼 크기를 바꾸지 않는다), netvsc 채널마다 512 KiB씩 두 방향 |
| SwapCached, KReclaimable에서 SReclaimable을 뺀 것, binder 버퍼 페이지, CPU별 free 페이지 목록 | 재지 않았다 | 이 값들은 보고에 없어서 모두 "unaccounted"에 들어간다 |

`hv_balloon`은 풍선으로 내준 페이지를 MemTotal에서 뺀다(`adjust_managed_page_count`). 핫 애드에서 아직 덮이지 않은 페이지도 MemTotal 밖이다. 그래서 `reserved_at_boot_kb`(온라인 - MemTotal)는 핫 애드 뒤 1,389,360K로 커지고, "부팅 때 커널이 잡은 것"이 아니라 풍선과 덮이지 않은 핫 애드를 함께 센다.

### 고친 것

- frameworks/native 0005(PR #668): `LegacyFramebufferSurface`에 0004와 같은 놓기를 넣었다. 마지막 클라이언트 합성 1초 뒤의 합성 없는 프레임에서 현재 버퍼를 돌려주고 큐의 빈 버퍼를 버리며, HWC가 본 버퍼 ID를 잊고, RenderSurface가 텍스처를 놓게 한다. 시험: `test_nfr1_android17_frees_the_client_target_whichever_framebuffer_surface_it_picks`. Framework build가 develop에서 돈 뒤에야 이미지에 들어간다.
- hwcomposer(PR #670): 호스트에 다시 붙는 동안 온 클라이언트 프레임도 세어, 클라이언트 타깃을 놓을 프레임을 2초 뒤에 요청한다(`ClientTargetUse`). 시험: `nfr1_a_client_frame_asks_for_the_frame_that_frees_the_client_target`.

기대: 렌더러의 ColorBuffer 63 MiB(2880x2880 둘, 디스플레이가 작으면 그만큼 적다)와 게스트 dumpsys의 DMA-BUF 63 MiB. 게스트 RAM은 거의 줄지 않는다(위).

### 확인하지 못한 것

- 모든 값. 새 Framework 이미지에서 클라이언트 합성(영상 재생) 뒤 logcat의 "its buffers are freed"와 dumpsys의 `LegacyFramebufferSurface` 슬롯이 비는지, 렌더러 private이 63 MiB 줄어드는지 재야 한다.
- 이 빌드에서 클라이언트 합성 782 프레임(`frame-counter=782`)이 언제 무엇 때문에 생겼는지. logcat에 SurfaceFlinger와 hwcomposer의 정보 줄이 거의 없다.
- "unaccounted"의 나머지(약 160 MiB). 게스트에서 `/proc/meminfo`의 SwapCached와 KReclaimable, `/proc/vmstat`의 `nr_memmap_pages`, `/proc/zoneinfo`의 pageset `count`, binder 통계를 함께 읽어야 나뉜다.

## R36. Google Play가 DSA에 Chrome 101(32비트 브라우저 빌드)을 내려 준 까닭 (FR-11, FR-25, FR-32)

**기준.** 소유자 PC의 DSA(Android 17 `16373615`, 지문 `Samsung/dsa_x86_64/dsa_x86_64:17/CP2A.260605.016/...`, 모델 `NT960XGP-G72AG`)를 adb로 읽기만 했다(`getprop`, `pm list features`, `pm list libraries`, `logcat -d`, `/proc/meminfo`). 게스트는 `ro.product.cpu.abilist=x86_64,arm64-v8a`, `ro.system.product.cpu.abilist32`가 빈 값, `ro.dalvik.vm.isa.arm64=x86_64`, `ro.zygote=zygote64`, `MemTotal` 2,542,800 kB다. 비교 대상은 이 PC의 SDK에 있는 `system-images/android-35/google_apis/x86_64`(`AE3A.240806.043`, `abilist32` 빈 값)다. `google_apis_playstore/x86_64`는 받다 만 폴더(`.installer`뿐)라 비교하지 못했다. 이미지는 `.scratch/chrome-trichrome/`에 복사해 7-Zip 24.08로 GPT, super, ext4를 차례로 풀고, APK는 aapt2(build-tools 36.0.0)로 읽었다. 버전 코드는 Chromium `build/util/android_chrome_version.py`(main)의 표로 풀었다. 버전 코드는 `{빌드}{패치 3자리}{패키지 1자리}{ABI 1자리}`이고, ABI 자리의 표는 빌드 5750에서 바뀐다. 작업이 끝난 뒤 복사본은 지웠다.

### 본 것

- Play가 설치한 Chrome은 `chromium-Monochrome.aab-stable-495106126`, 101.0.4951.61이다. 4951 / 061 / 2 / 6: 빌드가 5750보다 작아 옛 표를 쓰고, 패키지 자리 2는 MONOCHROME, ABI 자리 6은 intel `32_64`(브라우저는 32비트 x86, WebView만 64비트 x86_64)다. 32비트 ABI가 없는 기기에서 Android는 이 앱을 x86_64로 설치한다. x86_64 라이브러리에는 WebView만 있어서, Chrome은 시작하자마자 "Starting in 64-bit mode requires the 64-bit native library"로 끝난다(`am_crash` 세 번). Trichrome 라이브러리는 설치되지 않았다. Monochrome은 라이브러리 없이 혼자 도는 형식이기 때문이다.
- 에뮬레이터 이미지의 Chrome은 `product/app/Chrome`, `TrichromeLibrary`, `WebViewGoogle`(각각 `.apk.gz`와 `-Stub`)이고, 모두 124.0.6367.219, 버전 코드 636771938이다. 6367 / 219 / 3 / 8: TRICHROME, 새 표의 intel `64_32`(브라우저 64비트, WebView 32비트)다. Chrome과 TrichromeLibrary는 `lib/x86_64`에 코드(`libmonochrome_64.so` 129.7 MB)를, `lib/x86`에 빈 `libplaceholder.so`를 둔다. WebViewGoogle은 반대로 `lib/x86`에 코드, `lib/x86_64`에 빈 자리표시자를 둔다. 셋 다 `multiArch=true`이고 `use32bitAbi`가 없으며, minSdk 29, targetSdk 34다. 에뮬레이터에서 Chrome이 되는 까닭은 이미지가 64비트 브라우저 빌드를 미리 설치해 두기 때문이다. 이 PC의 AVD(`skylens35`, `google_apis`, RAM 2G)에는 Play가 없으니, 에뮬레이터의 결과는 Play가 무엇을 고르는지에 대해서는 아무것도 말하지 않는다.
- 사용자가 APKPure로 받은 `.xapk`는 Chrome 151.0.7922.174, 792217431이다. 7922 / 174 / 3 / 1: TRICHROME, 새 표의 arm `32_64`다. 기본 APK는 `lib/armeabi-v7a`에 코드, `lib/arm64-v8a`에 빈 자리표시자를 두고 `use32bitAbi=true`, `multiArch=true`, targetSdk 36이다. 패키지 관리자는 "The multiArch app's native libs don't support all the natively supported ABIs of the device"로 거부했다. Android 15부터 `forceMultiArchNativeLibsMatch` 플래그가 켜져 있고 targetSdk가 35 이상이며 ABI 지정이 없으면, multiArch 앱은 기기 고유 ABI마다 라이브러리를 가져야 한다(`PackageAbiHelperImpl`). 기기 고유 ABI는 `ro.dalvik.vm.isa.<isa>`가 없는 ABI라, DSA에서는 x86_64뿐이다. arm64는 번역이라 빠진다.
- 따라서 Play가 arm64 전용 multiArch 앱(targetSdk 35 이상)을 내려 주면 DSA의 패키지 관리자는 번역이 켜져 있어도 거부한다. 호스트 설치는 ABI를 지정하므로(`setAbiOverride`) 이 검사를 받지 않는다.
- 기능 비교: 에뮬레이터는 `android.hardware.bluetooth`, `bluetooth_le`, `location.gps`, `location.network`, `telephony.*`, `software.midi`를 더 알린다. 그러나 Chrome 101의 매니페스트(태그 `101.0.4951.61`)도 151도 `uses-permission-sdk-23 BLUETOOTH`로 `android.hardware.bluetooth`를 암묵적으로 요구한다(aapt2의 `uses-feature-sdk-23`). 두 버전의 조건이 같으므로, 기능 차이로는 101만 받은 것을 설명할 수 없다. Chrome이 쓰는 공유 라이브러리 가운데 DSA에 없는 것도 없다. `com.google.android.trichromelibrary`는 정적 라이브러리라 Play가 함께 준다.
- APKMirror에는 2026년의 Chrome에도 x86 + x86_64 빌드가 있다. 예를 들어 Trichrome Library Dev 788500038은 7885 / 000 / 3 / 8, intel `64_32`다. 그러니 DSA에서 돌 64비트 브라우저 빌드는 Play에 있는데, Play가 DSA에 주지 않는다.
- 메모리: Chrome은 64비트 브라우저를 RAM 8 GB 이상인 Android 10 이상 기기에만 주고, 나머지에는 32비트 브라우저 빌드(`32_64`)를 준다고 알려져 있다(2021년 출시 보도). DSA 게스트의 `MemTotal`은 2.4 GiB다. 그래서 RAM으로는 32비트 브라우저 빌드의 대상이고, 32비트 ABI가 없어 현재의 `32_64` 빌드는 맞지 않으며, 그런 제한이 없던 마지막 빌드인 Monochrome 101 `32_64`가 남았다고 본다. 이것은 증거에 맞춘 설명이지 확인한 것이 아니다. Play의 대상 지정은 서버에 있어 읽을 수 없다.

### 고친 것

- 호스트 설치(FR-11의 설치 창, 끌어 놓기, `dsa install`, `dsa apk-info`)는 Android가 보기 전에 네이티브 코드를 읽는다. 빈 파일은 코드로 치지 않는다. 64비트 코드(x86_64, 또는 번역을 거친 arm64-v8a)가 없고 32비트 코드나 다른 ABI의 코드만 있으면, 또는 `use32bitAbi`인데 64비트 쪽이 32비트 쪽의 라이브러리를 빠뜨리면, `unsupported-abi`로 거부하고 이유와 받을 빌드를 말한다. 정적 공유 라이브러리를 쓰고 64비트 ABI에 자리표시자만 둔 앱(Trichrome WebView `64_32`)은 64비트 코드가 라이브러리에 있으므로 받는다. 위 `.xapk`는 이제 Android에 가기 전에 이유와 함께 거부된다.
- Play로 설치된 앱은 호스트가 설치 전에 볼 수 없다. 대신 에이전트가 Chromium의 위 메시지로 끝난 앱도 알리고, 호스트는 그 앱의 APK가 32비트 코드를 갖고 ARM 실행으로도 길이 없으면 64비트판을 설치하라는 알림을 띄운다(FR-25의 알림과 같은 경로). Monochrome 101은 x86과 x86_64에 같은 이름의 라이브러리를 두므로, 이름 비교가 아니라 이 메시지로 알아본다.

### 사용자가 할 수 있는 것

- Play의 Chrome(Monochrome 101)을 지우고, 같은 버전의 Trichrome Library와 Chrome 짝을 DSA의 APK 설치로 설치한다. 버전 코드가 `38`로 끝나는 것(intel `64_32`, x86 + x86_64)이다. 라이브러리를 먼저 설치한다. ARM 번역이 켜져 있으면 `34`로 끝나는 arm `64` 짝(arm64-v8a 전용)도 되지만, 번역이라 느리다.
- 이렇게 설치한 Chrome은 Play가 이 기기에 맞는 빌드를 주지 않는 한 Play로 업데이트되지 않는다.

### 소유자가 정할 것(제안, SPEC에 없다)

- 게스트가 알리는 RAM을 8 GB 이상으로 하는 것. 위 설명이 맞다면 Play가 64비트 브라우저 빌드를 준다. 비용: VM 메모리 크기를 키우면 커널의 페이지 표(`struct page`)만 1.6%다(8 GiB에 128 MiB). 프레임워크가 보고하는 값만 키우면 앱이 그만큼 캐시를 크게 잡는다. 둘 다 메모리 목표와 부딪친다.
- FR-25가 ARM 번역기를 받는 것처럼, 사용자가 고를 때 Google x86_64 에뮬레이터 이미지에서 Chrome과 TrichromeLibrary를 꺼내 Google 앱 추가 구성 요소(FR-32)에 넣는 것. 이미지의 빌드가 64비트 브라우저 빌드이므로 DSA에서 돈다. 새 요구사항이다.
- `forceMultiArchNativeLibsMatch`를 끄거나, 번역되는 ABI도 기기 고유 ABI로 세게 하는 것. 프레임워크를 바꾸는 일이라 빌드 전에 소유자의 승인이 필요하다.

### 확인하지 못한 것

- RAM 가설. Play의 서버 쪽 대상 지정은 읽을 수 없고, 메모리를 바꾼 게스트로 시험하지 않았다.
- 실기. 빌드하거나 실행하지 않았다. 64비트 빌드 짝이 DSA에서 열리는지, 알림이 Chrome 101의 첫 시작에 뜨는지, `.xapk`가 설치 창에서 이유와 함께 거부되는지는 PC에서 본다.
## R37. 그래픽 렌더러(dsa-gfx)가 앱 하나에 655 MiB를 잡은 까닭 (NFR-1, NFR-2)

- 대상: v0.2.3, 소유자 PC(Intel Arc 내장 GPU, Windows 11). FLO 창 하나에서 dsa-gfx가 private 655 MiB, 상주 205 MiB였다. 로그는 2026-11-12의 logs-mem-now(dsa-wm.log의 렌더러 줄)이고, 렌더러 코드는 고정 리비전에 0001-0022를 적용한 gfxstream에서 읽었다. 이 PC에서 빌드나 실행은 하지 않았다.
- 방법: 렌더러가 스스로 세는 줄(GPU-only, CPU-mapped, imported)과 프로세스의 private을 시간 순으로 맞추고, 각 몫이 생기고 풀리는 코드를 따라갔다.
- 결과:

| 찾은 것 | 근거 | 고침 | 예상 절감 |
| --- | --- | --- | --- |
| 기기를 다시 만든 뒤 셈이 0이 되고, 게스트 기기의 할당은 처음부터 세지 않았다 | GPU 리셋(11384행) 뒤 "GPU-only 0 MiB in 0"인 채 private 399에서 983 MiB. makeDeviceObjectsLocked가 디스패치 표를 드라이버 값으로 다시 채운다. CPU-mapped는 모든 줄에서 0 | 패치 0023과 dsa_gfx_memory.cpp(PR #674) | 없음(측정을 바로잡는다) |
| 시작부터 128 MiB 스테이징 버퍼 | kDefaultStagingBufferSize를 시작 때와 기기를 다시 만들 때마다 할당·매핑했다. CPU가 색 버퍼를 읽고 쓸 때만 쓴다. 게스트 없이 시작한 렌더러가 private 195-201 MiB | 패치 0026(PR #680): 복사할 때 그 크기로 만들고 5초 쉬면 놓는다 | 최대 128 MiB |
| 닫힌 창의 색 버퍼가 다음 창이 올 때까지 남았다 | 0009의 retire 목록은 다음 색 버퍼를 만들거나 없앨 때만 본다 | 패치 0025와 1초 정리 스레드(PR #677) | 창 하나 몫(2880x1800 창에서 약 100 MiB) |
| VM이 끝나도 렌더러가 남은 것을 안고 다음 부팅을 맞았다 | 게스트 0개에서 336, 456 MiB(새 렌더러는 199). pid 64884가 Android 재시작을 넘겼다 | ServedVm(PR #683): 섬기던 VM이 사라지면 렌더러가 끝나고 새로 뜬다 | 137-257 MiB(로그 기준) |
| 렌더 스레드의 읽기 버퍼와 디코더 BumpPool이 가장 큰 전송의 두 배로 자라고 줄지 않았다 | ReadBuffer::getData, aemu BumpPool::freeAll | 패치 0027, aemu 0003(PR #681) | 스레드마다 가장 큰 전송의 두 배, 재지 않았다 |
| DeviceOpTracker가 펜스와 세마포어를 흘렸다 | "Leaking object" 130번, "leaking garbage objects on destruction" 112번. 폴링 전에 게스트가 리셋한 펜스의 작업은 영원히 대기로 보였다 | 패치 0024(PR #675) | 바이트로는 작다 |

- 남은 것: 게스트 프로세스마다 호스트에 VkDevice가 하나씩 있고(ANGLE), 드라이버의 기기별 몫과 ANGLE의 버퍼 풀은 이번 고침에 들지 않는다. 0023 뒤의 CPU-mapped 줄이 그 크기를 처음 보여 준다. 위 절감은 모두 실기에서 재지 않았다. 다음 측정에서 같은 조건(FLO 창 하나, 1분)으로 렌더러 줄을 비교한다.
- 결정: 위 고침을 develop에 넣었다. 기기별 몫을 줄일지(기기 공유 등)는 측정 뒤에 따로 정한다.

## R38. 비일관 캐시 메모리 형식과 일관 쌍둥이: ANGLE이 어느 형식을 고르는가 (PR-3, FR-4)

**기준.** R33의 제안 1(소유자 승인): v0.1.9의 싼 경로(비일관 캐시 형식, 앱의 `vkInvalidateMappedMemoryRanges`에서만 되읽기)를 되살리면서 Vulkan이 요구하는 HOST_VISIBLE|HOST_COHERENT 형식을 지킨다. ANGLE은 이미지 입력 빌드 16373615(Android 17)에 든 것을 `external/angle`의 `android-17.0.0_r1`(`1f4500d3`) 소스로 읽었다. 빌드하거나 실행하지 않았다.

**한 일.** guest/mesa 0012는 호스트가 캐시하는 호스트 가시 형식 T마다 둘을 보인다. T는 호스트가 보인 그대로(비일관) 제 인덱스에 두고, T|COHERENT 쌍둥이를 호스트의 형식들 뒤에 붙인다(`dsa_memory_types.h`). 호스트의 인덱스와 마스크는 그대로 게스트의 것이므로 색 버퍼 인덱스처럼 호스트가 준 값은 바뀌지 않는다. 쌍둥이 인덱스는 호스트로 갈 때 T가 되고, 호스트의 마스크에 T가 있으면 쌍둥이도 들어간다. 완료 시점(펜스, 세마포어, 큐와 장치 대기)의 되읽기는 일관 형식만 한다. Vulkan의 순서 규칙(플래그가 엄격한 부분 집합인 형식이 앞)은 호스트의 어떤 형식도 COHERENT가 없으므로 지켜진다.

**ANGLE이 고르는 형식.** ANGLE은 VMA로 고르고, VMA는 필수 플래그를 가진 형식 가운데 선호 플래그를 덜 놓친 것을, 같으면 앞의 것을 고른다.

| 경로 | ANGLE이 묻는 것 | 고르는 형식 |
|---|---|---|
| 텍스처 올리기 스테이징 (`CachedNonCoherent`) | 필수 HV+HC, 선호 없음 | T (비일관). 쓰고 `flush`한다 |
| 내부 `DynamicBuffer` (정점, 인덱스 변환, 기본 유니폼) | 필수 HV, 선호 HC 또는 없음 | 앞의 HV 형식 (T 또는 캐시 없는 형식) |
| `glReadPixels`와 장치 버퍼 매핑의 스테이징 (`CachedPreferCoherent`) | 필수 HV+HC, 선호 COH | 쌍둥이. 드물고, 읽기 전에 `invalidate`를 부른다 |
| GL 버퍼 `DYNAMIC_DRAW`, `STREAM_DRAW` | 필수 HV, 선호 COH(+HC) | 쌍둥이. 바꿀 ANGLE 스위치가 없다 |
| GL 버퍼 `DYNAMIC_READ`, `STREAM_COPY` 등 | 스위치에 따라 HV+HC 또는 HV+COH+HC | 이미지가 `preferCachedNoncoherentForDynamicStreamBufferUsage`를 켜서 T |
| GL 버퍼 `STATIC_*` | 내장 GPU면 DL+HV+COH 선호(`preferDeviceLocalMemoryHostVisible`), 아니면 DL | 이미지가 그 스위치를 꺼서 DL 전용 형식 |

HWUI는 `SkiaOpenGLPipeline`으로 ANGLE 위에서 그리므로(R19) 위 표를 그대로 따른다. 글리프 아틀라스와 비트맵 올리기는 T로, Skia의 정점, 인덱스, 유니폼 스트리밍(`DYNAMIC_DRAW`, `STREAM_DRAW`)은 쌍둥이로 간다. 장치는 그 버퍼에 쓰지 않으므로 완료 때의 되읽기는 호스트가 크기 0으로 답하는 왕복 하나와 렌더러의 조각 해시만 남는다(R33의 남은 비용). ANGLE은 비일관 형식에서 `flush`와 `invalidate`를 명시적 범위로 부르며, 그 범위는 `nonCoherentAtomSize`로 올림한다.

**함께 고친 것.** 비일관 형식의 사용자는 범위를 `flush`하고 `invalidate`한다. 인코더의 `vkFlushMappedMemoryRanges`는 `VK_WHOLE_SIZE`를 오프셋과 상관없이 매핑 크기만큼 보내 게스트 사본의 끝을 넘어 읽었고, 호스트 렌더러는 `VK_WHOLE_SIZE` 범위를 오프셋에서 할당 크기만큼 읽고 보내 매핑 끝을 넘는다. 0012는 보낼 바이트를 사본 안으로 자르고, 그림자 메모리의 `VK_WHOLE_SIZE` 범위를 호스트 할당 끝까지의 바이트 수로 바꾸어 보낸다.

**확인하지 못한 것.** 모두 CI와 실기의 몫이다. `dEQP-VK.info.device_memory_properties`, `dEQP-VK.memory.allocation.basic.*`, `dEQP-VK.memory.mapping.suballocation.full.*`(비일관 형식의 `flush`와 `invalidate`, 쌍둥이 할당)가 CTS 부분 집합에 있다. 크기 변경 지연과 `driver.readback` 줄의 변화는 재지 않았다. 호스트가 HV만 있는(캐시 없는) 형식을 보이는 GPU(NVIDIA 등)에서는 그 형식이 Vulkan이 허용하는 플래그 조합이 아니며(HV는 COH나 HC와 함께여야 한다), 이 변경 전부터 그렇다. ANGLE 속성(`debug.angle.feature_overrides_*`)이 앱 프로세스에서 읽히는지는 이미지에서 확인하지 않았다.

## R39. 읽기 전용 시스템 이미지를 게스트가 캐시하지 않고 호스트에서 매핑하기: 가상 영구 메모리와 DAX (NFR-1, NFR-2)

**질문.** 게스트는 읽기 전용 파티션(system, system_ext, product, vendor, 추가 기능 erofs 이미지)을 자기 페이지 캐시에 읽어 두고, Windows는 같은 이미지 파일을 자기 파일 캐시에 둔다. 같은 바이트가 두 벌이고, 게스트 쪽 벌은 VM이 잡는 메모리다(소유자 PC에서 약 200 MiB, R26의 페이지 캐시 214-741 MiB 가운데 일부). 읽기 전용 디스크를 Hyper-V 가상 영구 메모리(vPMEM)로 붙이고 게스트가 DAX로 마운트하면 게스트 캐시 없이 호스트의 매핑에서 바로 읽는가. 무엇이 필요하고, 무엇을 잃고, 얼마나 주는가.

**기준.** 이 조사에서 빌드하거나 실행하지 않았다. 설치된 DSA와 바탕 화면은 건드리지 않았다. 읽은 것은 아래 원본과 소유자 PC의 파일 크기다.

| 자료 | 버전 |
|---|---|
| HCS 스키마 참조(`VirtualPMemController`, `VirtualPMemDevice`, `VirtualPMemMapping`, `VirtualPMemBackingType`, `VirtualPMemImageFormat`) | learn.microsoft.com, 2026-11-11에 읽음 |
| hcsshim `internal/hcs/schema2/virtual_p_mem_*.go`, `internal/uvm/create_lcow.go`, `internal/vm/vmutils/constants.go`, `internal/guest/storage/pmem/pmem.go` | `main`, 2026-11-11 |
| WSL 커널 `Microsoft/config-wsl`(= `arch/x86/configs/config-wsl`), `arch/arm64/configs/config-wsl-arm64`, `drivers/acpi/nfit/core.c`, `drivers/nvdimm/{pmem.c,namespace_devs.c,pfn_devs.c,virtio_pmem.c,nd_virtio.c}`, `drivers/dax/super.c`, `drivers/md/dm-verity-target.c`, `fs/erofs/{inode.c,super.c}` | `linux-msft-wsl-6.18.54.1`(erofs, dax, dm는 같은 6.18 원본) |
| crosvm `src/crosvm/cmdline.rs`, `devices/device_virtio_pmem/src/lib.rs`, `Cargo.toml` | `b1aa4d87`(`versions.env`의 고정 리비전) |
| AOSP `build/make/tools/releasetools/build_image.py` | `main`, 2026-11-11 |
| Cuttlefish `aosp_cf_x86_64_only_phone-target_files-15581820.zip`의 `META/misc_info.txt`, `IMAGES/`, 파일 목록 | Android 16, 소유자 PC의 `.scratch/aosp-inputs` |
| 소유자 PC의 이미지 `C:\ProgramData\DSA\images\images\17.0.0-16373615-13\system.vhdx` | 크기만 읽음 |

### Windows: HCS의 가상 영구 메모리

1. 스키마. `VirtualMachine.Devices.VirtualPMem`은 `VirtualPMemController`다: `Devices`(번호에서 `VirtualPMemDevice`로, 2.0), `MaximumCount`(uint8, 2.0. 0이 아니면 `HostPath` 없는 빈 장치를 그 수까지 더한다), `MaximumSizeBytes`(2.0. 빈 장치의 크기, 없으면 512 MB), `Backing`(`Virtual` 또는 `Physical`, 2.1). 장치는 `HostPath`, `ReadOnly`, `ImageFormat`(`Vhdx` 또는 `Vhd1`, 2.0), `SizeBytes`와 `Mappings`(2.2, 한 장치에 여러 파일을 겹쳐 놓는 기능)를 가진다. 스키마 2.0과 2.1은 Windows 10 1809 SDK부터이므로 DSA가 쓰는 2.3 문서와 Windows 11 클라이언트에서 쓸 수 있는 필드다.
2. Microsoft 자신의 쓰임새(hcsshim, 리눅스 컨테이너용 유틸리티 VM). 루트 파일 시스템을 `root=/dev/pmem0`으로 부팅하고, 장치 0을 `HostPath` = rootfs.vhd, `ReadOnly: true`, `ImageFormat: "Vhd1"`(확장자가 vhdx일 때만 `Vhdx`)로 둔다. 기본 장치 수는 64(최대 128), 기본 크기는 4 GiB이고 `Backing`은 정하지 않는다. arm64에서는 장치 수를 0으로 해서 vPMEM을 쓰지 않는다. 게스트 쪽(`pmem.go`)은 ext4를 `MS_RDONLY`, `noload`로 마운트하고 DAX를 쓰지 않으며, dm-linear와 dm-verity를 pmem 위에 둔다. 곧 Microsoft는 vPMEM을 계층 공유에 쓰고, DAX는 쓰지 않는다. DSA가 DAX로 쓰는 것은 Microsoft가 보여 준 적 없는 조합이다.
3. 형식. vPMEM은 파일을 VM 주소 공간에 그대로 매핑하므로 평면 이미지가 필요하다. `Vhd1`(고정 VHD: 디스크 바이트 뒤 512바이트 꼬리말)은 hcsshim이 쓰는 형식이다. 이미지의 `system.vhdx`는 동적 VHDX라 그대로 쓸 수 없다. 사용자의 `addons.vhd`는 이미 고정 VHD다.
4. 크기 정렬. 스키마에는 정렬 규칙이 적혀 있지 않다. 게스트 쪽에서는 리눅스가 영구 메모리를 2 MiB 단위(subsection)로 매핑하고, 영역의 시작이나 크기가 그 단위가 아니면 페이지 구조를 만들지 못해 DAX가 꺼진다(`devm_memremap_pages`의 범위 검사, `nd_pfn_validate`의 `memremap_compat_align`). 그래서 디스크를 2 MiB 배수로 만든다.
5. Windows가 매핑한 페이지를 세는 방법. `Backing: "Virtual"`은 파일을 매핑한 것이고 `Physical`은 VM 메모리로 채운 것이라는 이름이지만, 문서에 설명이 없다. 매핑한 페이지는 깨끗한 파일 페이지이므로 vmmem 작업 집합에 들어와도 Windows가 대기 목록으로 내려 다시 읽을 수 있을 것으로 본다. 여러 사용자의 VM이 같은 이미지를 열면 한 벌을 나눠 쓸 것이다. 둘 다 확인하지 못했다(아래).

### 게스트 커널

1. WSL 설정에 이미 있는 것: `LIBNVDIMM=y`, `BLK_DEV_PMEM=y`(arm64는 `m`), `VIRTIO_PMEM=y`, `DAX=y`, `FS_DAX=y`, `FS_DAX_PMD=y`, `ZONE_DEVICE=y`, `MEMORY_HOTREMOVE=y`, `SPARSEMEM_VMEMMAP=y`, `ND_PFN=y`. 없는 것: `ACPI_NFIT`(Hyper-V vPMEM을 알리는 ACPI 표의 드라이버)이 두 아키텍처 모두 `m`이다. 이미지는 모듈을 싣지 않으므로 `android.config`에 `ACPI_NFIT=y`, `BLK_DEV_PMEM=y` 등을 적었다.
2. 원시 이름 공간의 DAX. `pmem.c`는 pfn 장치이거나 `pmem_should_map_pages()`가 참일 때만 블록 장치에 DAX를 준다. 그 함수는 영역에 `ND_REGION_PAGEMAP`이 있어야 참인데, `virtio_pmem.c`는 이 표시를 붙이고 `acpi/nfit/core.c`는 붙이지 않는다. 그래서 Hyper-V의 원시 이름 공간은 그대로는 DAX가 없다. 다른 길인 pfn 정보 블록(`NVDIMM_PFN_INFO`, 이름 공간 4 KiB 지점)은 장치에 써야 만들어진다(`nd_pfn_init`은 읽기 전용 영역이면 `-ENXIO`). 여러 VM이 나눠 쓰는 읽기 전용 이미지에는 쓸 수 없다. 그래서 패치(`pmem-dax.patch`)가 NFIT의 PM 영역에 `ND_REGION_PAGEMAP`을 붙인다. 이때 페이지 구조(4 KiB마다 64바이트, 1.56%)는 게스트 메모리에 놓인다.
3. by-name 링크. Android의 첫 단계 init과 ueventd는 부팅 장치 아래의 디스크에만 `/dev/block/by-name` 링크를 만들고, 디스크의 부팅 장치는 경로를 거슬러 처음 만나는 플랫폼 장치(또는 PCI 슬롯)로 정한다. NFIT의 NVDIMM 버스는 ACPI 장치 아래라 링크가 없다(VMBus가 그랬다, `vmbus-platform-device.patch`). virtio-pmem은 PCI 아래지만 crosvm이 pmem 장치의 슬롯을 스스로 고르고(`--pmem`에 `pci-address`가 없다), 정할 수 없는 슬롯을 부팅 장치로 적을 수 없다. 그래서 같은 패치가 두 버스를 각각 플랫폼 장치 `nfit`, `virtio-pmem` 아래에 둔다. NFIT의 DSM 호출과 알림은 계속 `acpi_desc->dev`(ACPI 장치)로 가고, virtio-pmem의 플러시는 영역의 `provider_data`(virtio 장치)로 가므로 부모를 바꿔도 깨지지 않는다.
4. erofs의 DAX(6.18). `dax`, `dax=always`, `dax=never` 마운트 옵션이 있고, 블록 크기가 페이지 크기여야 하며("unsupported blocksize for DAX"), 장치가 DAX를 못 하면 "DAX unsupported by block device. Turning off DAX."를 남기고 옵션을 지운 채 마운트한다. 파일마다는 `S_ISREG`이고 배치가 `EROFS_INODE_FLAT_PLAIN` 또는 `EROFS_INODE_CHUNK_BASED`일 때만 DAX다. 압축한 파일과 마지막 블록을 inode에 넣은 파일(FLAT_INLINE)은 이전처럼 캐시된다. 파일 기반 마운트(R26의 add-on 이미지)는 DAX 장치를 얻지 않는다.
5. device-mapper. dm-linear는 DAX를 통과시키고(`linear_dax_direct_access`, 파티션 시작을 더한다), dm-verity는 `direct_access`가 없다. 논리 파티션(super 안의 system 등)은 dm-linear만 두면 DAX가 되고, dm-verity를 두면 안 된다. `fs_dax_get_by_bdev`는 파티션의 시작과 크기가 페이지 배수가 아니면 "unaligned partition for dax"로 거절한다. sgdisk는 1 MiB, liblp는 1 MiB로 정렬하므로 맞는다.

### Android의 마운트 표와 검증

1. 마운트 표는 `androidboot.fstab_suffix`로 고른다. 첫 단계는 bootconfig, 그다음 커널 명령줄에서 읽지만, 두 번째 단계와 ueventd는 `ro.boot.*` 속성을 읽고 그 속성은 명령줄이 먼저 정한다(읽기 전용 속성이라 처음 값이 남는다). 그래서 호스트는 bootconfig에 더하지 않고 명령줄의 `androidboot.fstab_suffix`와 `androidboot.boot_devices`를 그 자리에서 바꾼다.
2. 이미지는 `fstab.dsa`에서 `fstab.dsa_dax`를 만든다. 논리 파티션 항목만 바뀐다: 마운트 옵션에 `dax=always`, fs_mgr 플래그에서 `avb`, `avb=...`, `avb_keys=...`를 뺀다. `/data`, `/metadata`, misc, zram, boot 계열의 항목은 그대로다.
   - 처음 쓴 설명("부팅이 vbmeta와 boot 이미지의 해시를 이전처럼 확인한다")은 틀렸다(보안 검토 M1). boot 계열 항목은 `recoveryonly`라 첫 단계 마운트가 건너뛰고, 첫 단계 init은 dm-verity로 마운트하는 항목이 있을 때만 검증 부팅(`AvbHandle::Open`)을 연다. 논리 파티션이 모두 `avb`를 잃으면 vbmeta를 확인하지 않고 `ro.boot.avb_version`도 정하지 않는다.
   - 그래서 `odm`(수백 KiB, 해시 트리는 최상위 vbmeta에 있다)은 항목을 그대로 두어 dm-verity로 마운트한다(`DIRECT_MAPPED_VERIFIED`, `image.json`의 `direct_mapped.verified_partitions`). 호스트가 만드는 디스크도 `odm`의 바이트를 해시 트리째 그대로 둔다. 이제 첫 단계가 vbmeta와 연결된 vbmeta, boot 계열의 해시를 보통 부팅처럼 확인한다. Image test의 측정은 두 모드의 `ro.boot.avb_version`과 커널 로그의 AVB, dm-verity 줄을 견주고, 매핑된 부팅에 값이 없거나 다르면 실패한다(실행 전, 확인하지 못함).
3. 검증. DAX와 dm-verity는 함께 쓸 수 없다. erofs에는 fs-verity가 없다. 그래서 이 방식에서는 매핑하는 파티션의 블록 검증을 게스트가 하지 않고 호스트가 맡는다: 디스크는 서비스가 서명된 목록으로 확인한 `system.vhdx`에서 서비스(SYSTEM)가 만든 사본이고, 만든 뒤와 서비스가 시작할 때마다 서명된 `image.json`의 SHA-256과 바이트 단위로 견준다(아래 "호스트가 만드는 디스크"). SYSTEM만 쓸 수 있는 폴더에 있고, VM에 읽기 전용으로 붙으며, 게스트 커널도 영구 메모리 디스크를 읽기 전용으로 둔다(`ND_REGION_READONLY`). 부팅은 이미 `verifiedbootstate=orange`, `device_state=unlocked`이므로 부팅 상태가 바뀌지 않는다. 잃는 것은 호스트 파일이 부팅 뒤 바뀌었을 때 게스트가 그것을 알아차리는 것이다. 이 설정을 기본으로 켜기 전에 소유자가 이 맞바꿈을 정해야 한다.

### 이미지의 압축

1. 공개 빌드(Android 16 `15581820`)의 `misc_info.txt`: `erofs_default_compressor=lz4hc,9`, `erofs_default_compress_hints`는 `0 .*\.apex$`(APEX만 압축하지 않음). 이미지 크기는 system 729 MB, system_ext 257 MB, product 250 MB, vendor 304 MB(합 약 1.55 GB)이고, 같은 파티션의 파일은 압축 전 959, 347, 364, 297 MiB(합 약 1.98 GiB)다. 곧 지금의 이미지에서는 APEX 말고는 DAX가 되지 않는다.
2. `make-image.py --uncompressed-erofs`는 `misc_info.txt`에서 압축기를 `none`으로, 압축 힌트와 파티션별 압축기, pcluster 크기를 빼고, `erofs_share_dup_blocks`(`build_image.py`에서 `--chunksize 4096`)를 켠다. 4 KiB 청크 배치는 FLAT_INLINE을 피하고(erofs가 DAX로 매핑하는 배치) 같은 블록을 한 번만 저장한다.
3. 막는 것: 소유자 PC의 `system.vhdx`(Android 17, 압축)는 1,803,550,720바이트다. 압축을 풀면 약 0.4 GiB가 늘어(위 비율, DSA가 앱을 빼고 odex를 더하는 몫은 재지 않았다) 2.2 GB 안팎이 되고, GitHub 릴리스 자산 하나의 한도(2 GiB)를 넘을 것으로 본다.
4. 결정(소유자, 2026-11-13): 릴리스 이미지는 지금처럼 압축해 내려받고, 압축하지 않은 DAX용 디스크는 PC가 스스로 만든다. 내려받는 크기는 그대로다.

### 호스트가 만드는 디스크

1. 무엇을 만드는가(`dsa_host_core::direct_mapped_disk`, 형식 1). 원본 `system.vhdx`의 가상 디스크(동적 VHDX를 그대로 읽는다, `dsa_host_core::vhdx`)에서 GPT와 super 앞의 작은 파티션(vbmeta, boot 계열)은 같은 자리에 그대로 두고, super의 liblp 메타데이터를 다시 쓴다. erofs 논리 파티션은 압축을 푼 사본으로 바꾼다: 같은 트리, 모드, 소유자, 시간, 링크 수, 확장 속성(SELinux 레이블, 파일 능력), 모든 inode를 확장 inode와 FLAT_PLAIN으로. `verified_partitions`(`odm`)와 erofs가 아닌 파티션은 그대로 복사한다. 파티션은 블록 장치 정렬(1 MiB)로 붙여 놓고, super는 마지막 파티션 뒤에서 끝난다. 원본 super는 8 GiB(`super_partition_size`, 대부분 빈 공간)라 그대로 두면 영구 메모리의 페이지 구조가 약 128 MiB가 되므로 줄인다. 그래서 커널 명령줄의 `blkdevparts`에서 super의 크기를 호스트가 바꿔 준다. 디스크는 2 MiB 배수, 뒤에 GPT 백업, Windows는 고정 VHD 꼬리말(식별자는 해시에서 만든다)을 붙인다.
2. 읽는 erofs 형식(커널 6.18 `fs/erofs`를 따랐다): FLAT_PLAIN, FLAT_INLINE, CHUNK_BASED, 압축 FULL과 COMPACT(4B, 2B 팩) 색인, LZ4(0 패딩, 부분 해제), PLAIN과 interlaced 클러스터, big pcluster, tail packing. 압축 프래그먼트, LZ4 외의 알고리즘, 긴 xattr 접두사, 4 KiB가 아닌 블록, 추가 장치는 거절한다. 거절된 이미지는 이 모드 없이 부팅한다.
3. 같은 바이트. 만드는 방법이 결정적이므로 이미지 빌드(`dsa-release direct-mapped`, release-image와 Image test의 이미지 작업)가 같은 사본을 만들어 그 SHA-256과 크기, super 크기를 `image.json`의 `direct_mapped.system_disk`에 적는다. `image.json`은 서명된 목록에 자기 해시로 실려 있으므로 이 해시도 서명된다. 목록 자체에 칸을 더하지 않은 까닭: 지금까지 나간 서비스는 목록의 모르는 키를 거절한다(`deny_unknown_fields`). 같은 방식으로 `system_disk_raw`(디스크 그대로의 해시)도 적어, Linux의 원시 사본(`system.img`)을 그것과 견준다(보안 검토 L5).
4. 서비스(`DirectMappedImages`, 서비스에 하나). 서비스가 시작할 때와 이미지를 내려받아 확인한 뒤 현재 이미지의 사본을 본다. 이전 실행이 만든 사본은 먼저 바이트 단위로 해시를 다시 견준다. 없거나 덜 됐거나 틀리면 만든다: 구간(디스크 앞, super 메타데이터, 파티션 하나씩, 끝)마다 `sync`하고 기록해, 멈춘 실행은 다음에 이어 간다. 다 만들면 `sync_all`하고 다시 읽어 해시를 견준 뒤에야 이름을 붙인다(보안 검토 H2). 틀리면 지우고 처음부터 한 번 더, 그래도 틀리면 이 모드 없이 부팅한다. 다른 이미지의 사본은 지운다. Windows는 `THREAD_MODE_BACKGROUND_BEGIN`(유휴 CPU, 아주 낮은 I/O와 메모리 우선순위), Linux는 nice 19와 유휴 I/O 등급으로 돈다. 사본은 Windows `%ProgramData%\DSA\direct-mapped\<version>.vhd`(SYSTEM만 쓰고, 관리자는 읽고 지우며, VM 그룹 `S-1-5-83-0`은 읽기만), Linux `/var/lib/dsa/direct-mapped/<version>.img`(root 0755, 파일 0644)에 둔다. 한 번에 하나만 돈다(보안 검토 L2).
5. 부팅. 이번 서비스 실행이 확인한 사본만 쓴다. 확인 중이면 최대 20초 기다리고, 아직 없으면 그 부팅은 이미지 자신의 디스크(SCSI 또는 virtio-blk, dm-verity)로 하고 만들기를 재촉한다. 압축된 이미지 그대로는 DAX로 붙이지 않는다(보안 검토 L4).
6. 시간과 자리(추정, 재지 않았다). 소유자 PC(Intel 노트북, SSD)의 Android 17 이미지: 압축된 데이터 약 1.6 GB를 읽고 약 2.0 GiB를 LZ4로 풀어 약 2.3 GB를 쓰고, 다시 2.3 GB를 읽어 SHA-256을 낸다. LZ4 풀기는 한 코어에서 초당 0.5-1 GB, 쓰기와 읽기는 SSD에서 초당 0.5-2 GB, SHA-256은 SHA 확장이 있는 CPU(Ice Lake 이후)에서 초당 1.5 GB 안팎, 없으면 0.4-0.5 GB로 보아, 한가한 PC에서 30초에서 1분 반, 다른 일이 디스크를 쓰면 낮은 우선순위 때문에 몇 분이다. 서비스가 시작할 때마다 하는 다시 확인은 2.3 GB 읽기와 해시로 2-6초다. 디스크는 사본만큼(약 2.3 GB) 더 쓰고, 만드는 동안 따로 더 쓰지 않는다(부분 파일이 곧 사본이다). 서비스 로그가 예상 크기, 15초마다 진행률과 남은 시간, 끝난 시간을 남기고, CI의 `dsa-release direct-mapped`가 러너에서 만든 시간을 로그에 적는다.

### 다른 호스트

- Linux(crosvm). `--pmem path=...,ro=true`. crosvm은 파일을 읽기 전용으로 매핑하고, 크기를 2 MiB 배수로 맞춘 매핑 영역을 만들어 끝을 익명 메모리로 채운다. 서비스가 만든 원시 디스크(꼬리말 없음)와 `addons.img`를 붙인다.
- macOS(Virtualization.framework). virtio-pmem이나 DAX 창(virtiofs의 공유 메모리 영역)에 해당하는 장치가 없다. 블록 장치로 남는다.

### 바꾼 것

- 커널: `android.config`에 영구 메모리와 DAX 설정, `patches/pmem-dax.patch`(NFIT 영역의 `ND_REGION_PAGEMAP`, NFIT와 virtio-pmem 버스의 플랫폼 부모, 새 영역 표시 `ND_REGION_READONLY`로 모든 영구 메모리 영역과 그 디스크를 읽기 전용으로). 시험 `test_nfr1_the_system_images_can_be_mapped_from_persistent_memory_with_dax`, `test_nfr1_the_pmem_patch_hunks_count_their_lines`, `test_nfr1_persistent_memory_disks_are_read_only_in_the_guest`.
- 이미지: 모든 이미지에 `fstab.dsa_dax`(파티션과 첫 단계 램디스크, `odm`은 dm-verity 그대로), `image.json`의 `"direct_mapped": {"fstab_suffix", "uncompressed_erofs", "verified_partitions", "system_disk"}`와 `system_disk_raw`, 시스템 디스크를 2 MiB 배수로, `--uncompressed-erofs`(연구용으로 남김), `check-image.py`의 확인. Google 앱과 번역기 스크립트에 `gapps_image=dax`, `arm_translation_image=dax`일 때 각 이미지의 파티션에서 `dax=always`로 마운트하는 동작. 시험 `test_nfr1_*`(make-image).
- 추가 기능 디스크(호스트 공통): 각 이미지의 바이트를 덮는 GPT 파티션 `dsa_gapps`, `dsa_arm_translation`을 erofs 파티션 안에 겹쳐 둔다(리눅스 GPT 파서는 겹침을 막지 않는다). 디스크 크기를 2 MiB 배수로. 보통 부팅은 이전처럼 파일에서 마운트하고 새 파티션을 쓰지 않는다. 이전 DSA의 디스크는 이 모드로 처음 부팅할 때 다시 쓴다.
- 호스트: 설정 `direct_mapped_images`(기본 꺼짐, Windows `dsa-hostd.json`, Linux 설정 파일). 위의 "호스트가 만드는 디스크"가 사본을 만들고 확인한다(처음 안의 `CreateVirtualDisk`로 부팅 때 고정 VHD를 만들던 방식은 해시를 확인하지 않고 8 GiB를 다 써서 버렸다). Windows는 x86_64에서만 HCS 문서에 `VirtualPMem`(장치 0 시스템, 장치 1 추가 기능, `ReadOnly`, `Vhd1`, `Backing: Virtual`)을 두고 그 디스크들을 SCSI에서 뺀다. Linux는 `--pmem`. 둘 다 명령줄의 부팅 장치에 `nfit` 또는 `virtio-pmem`을 더하고, 표를 `dsa_dax`로, `blkdevparts`의 super 크기를 사본의 것으로 바꾼다. 사본이 없으면 그 부팅은 이전처럼 붙인다.
- 측정: Image test의 "Measure the direct-mapped read-only disks against the cached ones on the booted image". 공개하는 그대로의 이미지로, 서비스가 사본을 만들고 확인할 때까지(최대 15분) 기다린 뒤 Android를 다시 시작해 DAX로 붙이고, Google Play와 창 하나를 연 채 재고, 서비스를 설정을 끈 채 다시 띄워 같은 것을 잰다. 매핑된 부팅에서 `/sys/block/pmem*/ro`가 모두 1인지, `dd` 쓰기 시도 뒤에도 호스트 사본의 해시가 같은지, `ro.boot.avb_version`이 이미지 자신의 디스크로 한 부팅과 같은지도 본다. 이미지 작업은 사본의 erofs를 `fsck.erofs`로 검사하고, 원본과 함께 풀어 파일, 모드, 소유자, 링크가 같은지 견준다(실패해도 다른 확인을 막지 않는다). 따로 만들던 압축하지 않은 이미지(`direct-mapped-image`)는 없앴다. 게스트 페이지 캐시, 사용량, VM 상주와 private, crosvm의 익명/파일/공유 페이지를 작업 요약에 남긴다. 매핑된 부팅이 `/system`, `/vendor`, `/product`, `/system_ext`, `/mnt/dsa-gapps`를 `dax=always`로 마운트하지 못했으면 실패한다.

### 기대하는 절감

- 게스트 페이지 캐시에서 읽기 전용 파티션과 Google 앱 이미지의 몫이 빠진다. 소유자 PC의 약 200 MiB 가운데 압축하지 않은 이미지에서는 대부분, 지금의 압축 이미지에서는 APEX 몫만이다(APEX 페이로드는 loop와 dm-verity 위 ext4라 그 안쪽은 여전히 캐시된다).
- 대신 게스트가 매핑한 디스크의 페이지 구조를 잡는다: 압축하지 않은 시스템 디스크 약 2.2 GB에 약 34 MiB, Google 앱 디스크 약 0.6 GB에 약 9 MiB. 이것은 되돌릴 수 없는 커널 메모리다.
- 그래서 VM이 잡는 몫은 약 100-170 MiB 주고(추정), 같은 페이지는 Windows 파일 캐시에 한 벌만 남을 것으로 본다. 앱이 열려 있을 때 이미지의 실행 코드를 다시 읽는 일(R26의 되읽기)은 게스트 회수의 대상이 아니게 된다.

### 확인하지 못한 것

- 실제 Hyper-V에서 되는지 전부. Windows 11 클라이언트의 WSL이 아닌 HCS VM이 `VirtualPMem`과 `Vhd1`을 받는지, `MaximumSizeBytes`가 파일이 있는 장치의 크기를 제한하는지, NFIT가 어떤 모양(라벨 없는 원시 이름 공간인지, 읽기 전용 표시)으로 오는지, 영역의 물리 주소가 2 MiB에 맞는지. 소유자 PC에서 설정을 켜고 부팅해 콘솔 로그의 `nd_pmem`, `pmem0`, erofs의 DAX 줄과 `/proc/self/mountinfo`의 `dax=always`를 보고, `dsa memory`로 게스트 캐시와 vmmem 상주, private를 끈 때와 견줘야 한다. 작업 관리자가 매핑된 파일 페이지를 vmmem의 메모리로 보이는지, 메모리가 모자랄 때 Windows가 그것을 대기 목록으로 내리는지도 그때 본다.
- ARM64 Windows. hcsshim이 vPMEM을 끄므로 DSA도 쓰지 않는다. 되는지 시험한 적은 없다.
- CI의 첫 측정값. 이 변경의 develop 실행이 처음 남긴다. 측정이 끝나기 전에는 설정을 기본으로 켜지 않는다.
- 호스트가 만드는 디스크 전부. 이 컴퓨터에서는 빌드도 시험도 하지 않았다(컴파일 확인만). 실제 Android 이미지의 erofs를 읽는 코드가 맞는지는 CI의 `fsck.erofs` 비교와 매핑된 부팅이 처음 보여 준다. 만드는 시간과 자리는 위의 추정이고, CI 러너의 값과 소유자 PC에서의 값은 아직 없다.
- 결정이 남은 것: 매핑하는 파티션의 dm-verity를 포기하는 맞바꿈(위 3). 그때까지 설정은 기본으로 꺼져 있다.

## R40. 쓰지 않는 메모리를 더 작은 조각으로, 더 빨리 돌려주기: 빈 페이지 보고의 남은 틈 (NFR-1, NFR-2)

**목표.** 소유자 PC(0.2.4-dev.5)에서 `dsa memory`의 "the VM holds N MiB beyond what Android uses"는 유휴 때 0-8 MiB, 부하 뒤에는 더 컸다. vm 상주는 760-1490 MiB, 게스트 사용은 687-1595 MiB였고, 앱을 닫은 뒤 메모리가 천천히 돌아왔다. 0.2.5 메모리 단계(소유자 승인)로 수십 MiB를 더 작은 조각으로, 더 빨리 돌려준다.

**방법.** 빌드하거나 실행하지 않았고 바탕 화면과 설치된 DSA는 건드리지 않았다. 고정 커널(`linux-msft-wsl-6.18.54.1`)의 `mm/page_reporting.c`, `mm/page_reporting.h`, `mm/page_alloc.c`, `mm/compaction.c`, `drivers/hv/hv_balloon.c`를 받아 읽었다(`.scratch/kernel-src/`). DSA의 패치를 차례로 적용하고 새 패치 둘을 `patch --fuzz=0`으로 원본에 적용해 결과가 같은지 확인했다. 컴파일과 시험은 CI가 한다.

**찾은 것.**

1. 보고 순서는 이미 가장 작다. Windows는 작은 백킹 페이지를 쓸 수 있는 빌드에서 0(4 KiB), 그 밖에는 9(2 MiB)이고(`page_reporting_order_for_build`), Linux(crosvm)와 macOS는 0이다. hv_balloon은 Hyper-V가 작은 범위를 거절하면 스스로 9로 돌아간다("Underlying Hyper-V does not support order less than 9"). 그래서 순서를 더 낮출 곳은 없다. 보고 한 번은 범위 최대 32개(`PAGE_REPORTING_CAPACITY`)를 hypercall 하나로 보낸다. 순서 0에서는 흩어진 4 KiB 조각마다 범위 하나이므로 범위 수가 늘지만, 묶음이 32개라 hypercall은 그 1/32이다.
2. 지연도 이미 없다. `page-reporting-no-delay.patch`가 2초 지연을 0으로 했고, 한 번에 목록의 1/16만 처리하는 예산이 끝나면 곧바로 다음 패스가 돈다. dsa-channeld는 5초마다 보고, 앱이 닫히면 기다리지 않고 회수한다(PR #724의 순서: 깨끗한 페이지 캐시, 그다음 zram). 이 순서는 그대로 두었다.
3. Hyper-V의 64 KiB 폴트 클러스터 때문에 생기는 틈이 남아 있었다. 할당자가 보고된 블록을 내주고 게스트가 그것을 쓰면 Hyper-V는 클러스터 전체(16 페이지)를 다시 들인다. 그 안의 다른 빈 블록도 다시 VM의 메모리가 되지만 게스트는 그것을 여전히 보고된 것으로 표시해 두고 다시 내놓지 않는다. 지금까지는 유휴 회수와 writeback 끝의 `rereport`만 이것을 돌려받았으므로, 앱을 쓰는 동안 이 몫이 쌓였다(R26의 "가설"). 할당 경로(`page_del_and_expand`)에서 보고된 블록이 나가는 순간을 알 수 있고, 그 블록이 클러스터보다 작으면 클러스터의 나머지 빈 블록은 버디 머리가 자기 순서에 맞춰 정렬되어 있으므로 페이지 16개를 한 번 훑으면 모두 찾는다. 나눠진 블록의 나머지(`expand`)는 원래 보고 표시가 없으므로 다음 패스가 보고한다.
4. 순서 0에서 압축 정리(compaction)는 보고에 쓸모가 없고 해롭다. 모든 빈 페이지가 그대로 보고되므로 블록을 모을 필요가 없다. 반면 압축 정리는 페이지를 빈 페이지로 복사하는데, 그 빈 페이지는 대개 호스트가 이미 돌려받은 것이라 호스트가 다시 백킹하고(클러스터째), 떠난 페이지는 그다음에야 보고된다. 유휴 회수의 `compact_memory`와 작업 집합 다듬기의 `compact_memory`, 배경 압축 정리(`compaction_proactiveness` 40)가 모두 그렇다. 앱을 닫은 뒤 VM 메모리가 한 번 오른 뒤에야 내려간 까닭의 하나로 본다(재지 않았다).
5. 게스트는 무엇을 보고했는지 내보이지 않았다. 호스트는 vm 상주와 게스트 사용의 차이만 보므로, 게스트가 아는 틈(아직 보고하지 않은 빈 메모리)과 게스트가 모르는 틈(보고했는데 호스트가 다시 들인 것)을 나눌 수 없었다.
6. macOS의 Virtualization framework 풍선(`VZVirtioTraditionalMemoryBalloonDevice`)이 빈 페이지 보고를 받는지는 확인하지 못했다. 돌려주는 길은 공통 `MemoryGrowth`의 풍선 목표다. 압박이 없는 첫 보고에서, 마지막 변경 5초 뒤 사용량 더하기 여유(사용량의 1/3, 최소 768 MiB)로 줄인다. 바꾸지 않았다. 여유를 줄이는 것은 늘리고 줄이기가 흔들리는 비용과 맞바꿈이므로 따로 정한다.

**바꾼 것.**

1. 커널 `patches/page-reporting-stats.patch`: 읽기 전용 `page_reporting.reported_kb`(지금 보고된 것으로 표시된 빈 메모리, 읽을 때 빈 목록을 센다)와 `reported_total_kb`(부팅 뒤 보고한 양). 쓰기는 `-EPERM`으로 거절한다.
2. 커널 `patches/page-reporting-taken-clusters.patch`: `page_reporting.fault_cluster_order`(기본 0, 꺼짐). 할당자가 보고된 블록을 내주고 그 블록이 클러스터보다 작으면 같은 클러스터의 빈 블록에서 보고 표시를 지우고 보고를 청한다. 그 양을 `refaulted_total_kb`가 센다. 할당 한 번에 `page_reported` 검사 하나가 더해지고(정적 키 뒤), 보고된 작은 블록이 나갈 때만 페이지 16개를 훑는다.
3. 호스트: `dsa_host_core::memory::page_reporting_cmdline`이 순서, 클러스터(있을 때), `androidboot.dsa.memory_compaction=on`(순서가 0보다 클 때만)을 명령줄에 넣는다. Windows는 작은 백킹 페이지를 쓸 때 클러스터 4를 알린다. 콘솔 머리말이 명령줄을 적기 전에 `fine_grained_memory`를 정하도록 순서를 바꿨다. Linux는 crosvm이 범위마다 돌려받으므로 클러스터가 없고, 설정한 순서가 0보다 클 때만 압축 정리를 청한다. macOS는 순서 0이라 그대로다.
4. 이미지: `dsa-channeld.rc`의 유휴 회수와 작업 집합 다듬기에서 `compact_memory`를 `ro.boot.dsa.memory_compaction=on` 조건이 붙은 따로의 동작으로 뺐다. 같은 트리거의 동작은 정의 순서대로 돌므로 순서는 "메모리를 푸는 것, (조건부) 압축 정리, `rereport`와 속성 되돌리기"다. `dsa-memory.rc`는 부팅 때 `compaction_proactiveness`를 0으로 하고, 같은 조건에서만 40으로 한다. 할당에 연속 메모리가 필요할 때의 압축 정리(kcompactd, 직접 압축)는 그대로 돈다.
5. 측정: 에이전트가 세 값을 `GuestMemory`(제어 프로토콜의 27-29번)로 보내고, `memory.cil`이 그 세 파일을 에이전트만 읽게 한다. 세션이 같은 부팅의 두 보고에서 분당 보고량을 낸다. `dsa memory`는 "free page reporting: N of M MiB free is back on the host, K MiB not yet; T MiB reported since boot (R MiB a minute since the report before); F MiB taken back in with a neighbour and reported again"을 적고, `--json`은 `guest.page_reporting`에, 서비스 로그의 메모리 줄은 끝에 같은 것을 적는다. CI 메모리 측정의 두 표에도 "guest free"와 "guest free handed back to the host"를 더했다.

**기대하는 절감(재지 않았다).** 앱을 쓰는 동안 클러스터로 다시 들어온 빈 페이지: R26이 vm private와 게스트 사용의 차이로 본 130-310 MiB 가운데 이 몫이 수십 MiB라면 그것이 앱을 쓰는 동안에도 돌아간다. 앱을 닫은 뒤의 압축 정리 한 번이 옮기던 페이지(게스트 사용의 수백 MiB)를 호스트가 잠깐 다시 백킹하던 봉우리와 그 시간이 없어진다. 배경 압축 정리가 쓰던 CPU도 없어진다. 비용은 클러스터를 다시 보고하는 hypercall(보고된 작은 블록이 나갈 때마다 최대 범위 15개)과, 할당에 큰 연속 블록이 필요할 때 압축 정리를 그때 하는 지연이다.

**확인하지 못한 것(PC에서 잴 것).**

- 위 수치 모두. 같은 이미지, 같은 앱으로 바꾸기 전(0.2.4-dev.5)과 뒤를 견준다. `dsa memory`를 앱을 연 채, 닫은 직후, 1분 뒤, 5분 뒤에 읽어 vm 상주와 private, "beyond what Android uses", 새 "free page reporting" 줄의 "not yet"과 "taken back in with a neighbour", 분당 보고량을 적는다. 앱을 닫은 뒤 vm 상주가 오르지 않고 바로 내려가는지, "beyond"가 부하 뒤에도 작게 남는지 본다.
- `refaulted_total_kb`가 실제로 자라는지. 자라지 않으면 Hyper-V가 클러스터 안의 이웃을 들이지 않는다는 뜻이므로, 그때는 패치 2의 효과가 없고 R26의 가설도 틀린 것이다.
- `reported_kb`를 읽는 비용. 빈 블록이 많을 때 빈 목록 전체를 영역 잠금 아래에서 센다. 에이전트는 5분마다와 `dsa memory` 때만 읽는다.
- 압축 정리를 끈 뒤 GPU, 네트워크처럼 연속 메모리를 쓰는 할당이 느려지지 않는지(커널 로그의 할당 실패, `/proc/vmstat`의 `compact_stall`).
- Kernel test가 두 패치를 컴파일하는지, Image test가 SELinux enforcing에서 에이전트가 세 파일을 읽게 하는지(부팅 로그의 `avc`, `dsa memory`가 "does not say what it reported"를 적지 않는지).

## R41. system_server와 부팅이 잡는 메모리 줄이기: 고정된 페이지, WebView zygote, 힙 여유, 부팅마다 뜨는 앱 (NFR-1, NFR-2)

**기준.** 소유자 PC의 0.2.4-dev.5(Android 17 x86_64)에서 `system`(system_server)이 PSS 93-137 MiB(상주 78-132), 쉬는 안드로이드가 687 MiB를 쓴다는 측정에서 출발했다. 이 조사는 2026-11-13에 했고, 이 컴퓨터에서 이미지와 프레임워크를 빌드하거나 부팅하지 않았다. 읽은 것: 이미지 빌드가 고정한 frameworks/base 커밋(`94b4c163`, Android 17; `45034f06`, Android 16)의 `SystemServer.java`, `PinnerService.java`, `webkit/SystemImpl.java`, `WebViewUpdateServiceImpl2.java`, `WebViewZygote.java`, `Process.java`, `ProcessList.java`, `ZygoteInit.java`, `ZygoteConfig.java`, `core/jni/AndroidRuntime.cpp`, `core/res/res/values/config.xml`, ART main의 `runtime.cc`, `gc/heap.cc`, `parsed_options.cc`, Cuttlefish의 프레임워크 오버레이(고정 설정 없음), DynamicSystemInstallationService와 DeviceDiagnostics의 매니페스트, Android 16 published build(15581820)의 build.prop과 권한 파일, 11월 12일 develop의 Image test 메모리 측정(`memory-measurement`, Google Play와 설정 창 하나), 11월 5일에 만든 Android 16 서명 이미지(`.scratch/test-f5c7dbb`)의 APK와 `services.jar`. 이전 작업(R26의 기능 거두기, TeleService, 예제 HAL)은 다시 하지 않았다.

**찾은 것.**

1. PinnerService가 홈 앱과 WebView를 mlock으로 고정한다. AOSP 기본값은 홈 앱 APK 60 MiB(`config_pinnerHomePinBytes`), WebView APK 20 MiB(`config_pinnerWebviewPinBytes`)이고, 각 APK의 odex, vdex, 앱 이미지는 따로 고정되며 전체 한도(메모리의 10%, 4 GiB 게스트에서 약 400 MiB)만 받는다. Cuttlefish 오버레이는 이 값을 바꾸지 않는다. DSA의 홈 앱은 에이전트다(매니페스트의 `CATEGORY_HOME`). Android 16 서명 이미지에서 에이전트 APK는 4.2 MiB, WebView APK는 263 MiB(그중 20 MiB가 고정), WebView odex는 6.7 MiB다. 고정된 페이지는 system_server의 주소 공간에 매핑되어 그 PSS에 들고(측정의 `.apk mmap` 합 72.9 MiB), 회수도 zram 압축도 되지 않아 유휴 회수(`drop_caches` 포함)가 돌려주지 못한다. 쉬는 동안 메모리를 호스트가 돌려받아야 한다는 제약에 어긋난다.
2. WebView zygote는 부팅 때 뜬다. `WebViewUpdateServiceImpl2.startZygoteWhenReady`가 RELRO를 기다린 뒤 `SystemImpl.ensureZygoteStarted`(본문은 `WebViewZygote.getProcess()` 하나)를 부른다. 렌더러를 시작할 때 활동 관리자가 부르는 `Process.startWebView`도 같은 `getProcess()`를 부르고, 이것은 zygote가 없으면 띄운다. 그래서 부팅 때의 호출만 빼면 첫 렌더러에서 뜬다(R26의 4는 services.jar를 고칠 길이 없어 남겨 둔 것이다. 지금은 `SERVICES_CODE`가 그 길이다). Android 16 `services.jar`에서 `getProcess`를 부르는 메서드는 `SystemImpl.ensureZygoteStarted` 하나였다(R8이 인라인하지 않았다). 측정의 `webview_zygote` PSS 5.0 MiB, 소유자 PC 6.9 MiB(R26).
3. ART는 전경 프로세스의 힙 여유에 `ForegroundHeapGrowthMultiplier + 1`을 곱한다(`runtime.cc`, 기본 2.0이라 3). `heapmaxfree` 4m에서 system_server, 화면의 앱, 영구 프로세스는 GC 뒤 최대 12 MiB를 비워 둔다. 저메모리 기기는 1.0이다. 속성은 `dalvik.vm.foreground-heap-growth-multiplier`(허용 범위 0.1-5.0)다.
4. 부팅 때 뜨고 할 일이 없는 앱. 측정의 `com.android.dynsystem`과 `com.android.dynsystem:dynsystem`(PSS 4.5 MiB씩), `com.android.devicediagnostics`(4.7 MiB). 모두 `BOOT_COMPLETED` 수신기 하나만으로 뜬다. dynsystem의 수신기는 DSU 이미지가 돌 때 알림을 띄우려 서비스를 시작하고, 서비스는 아니면 스스로 멈춘다. DeviceDiagnostics는 휴대전화 중고 매입의 진단(화면, 터치, 배터리, 인증)이고 수신기는 재부팅 뒤 매입 평가를 이어 간다.
5. `ro.config.isolated_compilation_enabled=true`(Android 16 build.prop)로 system_server가 IsolatedCompilationService를 띄우고 매일 composd와 VM 관리자를 시작하는 작업을 건다. 보호 VM에는 게스트 안의 KVM이 있어야 하는데 Hyper-V 게스트에는 없다.

**바꾼 것.**

| 변경 | 무엇이 주나 | 기대(재지 않음) |
|---|---|---|
| 프레임워크 오버레이: `config_pinnerHomePinBytes` 0, `config_pinnerWebviewPinBytes` 0, `config_pinnerMaxPinnedMemoryPercentage` 0 | 고정된 에이전트 APK와 그 odex·vdex·앱 이미지, WebView APK 20 MiB와 odex 6.7 MiB. 잠긴 페이지가 보통의 페이지 캐시가 되어 쉬는 동안 돌아간다. 비용: 유휴 회수 뒤 에이전트나 WebView가 다시 쓰는 코드는 디스크에서 다시 읽는다(페이지마다 수 ms 안쪽). 앱 시작에서 에이전트가 하는 몫이 그만큼 늦을 수 있어 NFR-4로 확인한다 | 고정 약 31-37 MiB(에이전트 APK 4.2와 그 컴파일 결과물, WebView 20과 6.7)가 회수 가능해진다. system_server PSS는 그만큼 줄고(다른 프로세스와 나누는 몫 빼고) 유휴 회수 뒤 게스트 사용이 같은 만큼 준다 |
| `services.jar`: `SystemImpl.ensureZygoteStarted`와(R8이 인라인했을 때를 위해) `startZygoteWhenReady`의 `WebViewZygote.getProcess` 호출을 nop으로. check-image는 services.jar 어디서든 그 호출이 남으면 거절한다 | WebView를 쓰는 앱이 없는 동안의 webview_zygote | 5-7 MiB PSS. 비용: 부팅 뒤 첫 WebView가 zygote 시작과 WebView 프리로드(수백 ms)를 한 번 기다린다. 렌더러는 비동기로 뜨므로 창의 첫 프레임(NFR-4)은 기다리지 않고 웹 내용이 그만큼 늦게 그려진다 |
| `dalvik.vm.foreground-heap-growth-multiplier=1.0`(곱은 3에서 2) | 전경 힙의 GC 뒤 여유가 최대 12 MiB에서 8 MiB로 | system_server 0-4 MiB, 그 밖의 전경 힙마다 0-4 MiB. 비용: 전경 프로세스의 GC가 약 1.5배 잦다(동시 GC, 멈춤 1 ms 안). 성장 한도는 그대로 |
| `ro.config.isolated_compilation_enabled=false`(vendor build.prop에는 쓰지 않는다) | IsolatedCompilationService와 매일의 composd 시도 | 1 MiB 안쪽과 깨어남. 기기 안의 odrefresh 컴파일은 VM이 필요 없어 그대로다 |
| DynamicSystemInstallationService와 DeviceDiagnostics의 매니페스트에서 부팅 동작만 받는 수신기를 뺀다(`remove_boot_receivers`, 다른 동작도 받는 수신기는 남긴다). 앱은 남는다 | 부팅마다 뜨던 세 프로세스 | 약 13.7 MiB PSS(캐시 프로세스라 대부분 결국 zram이나 lmkd 몫이지만 그전까지 잡는다). 개발자 옵션의 DSU 로더와 설정의 진단 항목은 그대로 앱을 띄운다 |

Android 16 서명 이미지의 두 APK에 수신기 빼기를 적용해 보니 각각 `.BootCompletedReceiver`(이름이 짧은 채로 컴파일됨)와 `com.android.devicediagnostics.BootCompleteReceiver`가 빠지고, `aapt2 dump xmltree`와 `dump badging`이 고친 매니페스트를 읽었다. 같은 이미지의 services.jar에 `SERVICES_CODE`를 적용하면 `getProcess`를 부르는 메서드가 남지 않았다.

합: 고정 해제 31-37 MiB(회수 가능해짐), WebView zygote 5-7, 부팅 앱 약 14, 힙 여유 2-10, 합쳐 약 50-65 MiB를 기대한다. system_server 자체의 PSS 감소는 고정 해제와 힙 여유에서 오는 약 25-40 MiB로 본다.

**살펴보고 바꾸지 않은 것과 그 까닭.**

- 기능으로 서비스 끄기. 남은 기능 가운데 서비스를 가르는 것은 USB(`usb.host`, `usb.accessory`: 끄면 `UsbManager`가 null이라 그것을 부르는 앱이 죽고, 호스트가 USB 기기를 빌려주는 길도 막힌다), 인쇄, 백업, 동반 기기, 자동 완성, 자격 증명, PIP, 위젯(앱과 WSA가 쓰는 기능)뿐이다. 텔레포니, NFC, UWB, Thread, 블루투스, 생체 인증, 적외선, 컨텍스트 허브, Wi-Fi Direct·Aware·RTT, 기기 잠금은 이미 거뒀다. VR, 자동차, TV 입력, HDMI-CEC, 튜너, 방송 라디오는 기능이 없어 이미 뜨지 않는다. smartspace, 앱 예측, 검색 UI, 음악 인식, 앰비언트 컨텍스트, 배경 화면 효과, 콘텐츠 캡처, 번역은 패키지 이름 설정이 비어 있어 이미 뜨지 않는다.
- 꿈(DreamManager), 색 표시(ColorDisplay), 트와일라잇은 조건 없이 시작한다. 끄려면 services.jar에서 시작 호출을 빼야 하는데, 그 서비스를 찾는 다른 서비스(전원, 디스플레이)가 null을 견디는지 확인하지 못했다.
- `config_enableVirtualDeviceManager` 끄기. 아끼는 것이 작고, 동반 기기와 앱 스트리밍, 그리고 `VirtualDeviceManager`를 찾는 앱에 null이 간다.
- `FEATURE_SLICES_DISABLED`로 SliceManagerService 끄기. 설정의 패널과 슬라이스를 쓰는 앱이 깨질 수 있고 아끼는 것은 작다.
- `config.disable_networktime`. 호스트는 깨어날 때만 시각을 보내므로, 그 사이 게스트 시계는 NTP가 맞춘다.
- `config.disable_systemtextclassifier`. 앱의 텍스트 선택(링크, 주소, 전화번호 인식)이 쓴다.
- preloaded-classes 줄이기. 프리로드되는 클래스 대부분이 이미 부팅 이미지(`boot.art`)에 있고, zygote가 미리 올린 것은 모든 앱이 나눠 쓴다. 줄이면 앱마다 같은 것을 다시 올려 합은 는다(R26). 부팅 이미지는 프레임워크 빌드가 있어야 다시 만든다.
- `ro.zygote.disable_gl_preload`. zygote가 미리 연 ANGLE과 그 재배치된 페이지를 앱이 COW로 나눠 쓰므로, 끄면 앱마다 자기 사본을 만든다.
- USAP 풀. 이미 꺼져 있다(`dalvik.vm.usap_pool_enabled=false`, 측정에 `usap` 프로세스 없음). 장치 구성(`runtime_native.usap_pool_enabled`)이 속성보다 앞서므로 이미지로 막을 수도 없다. Play 서비스가 이 값을 켜는지는 PC에서 본다.
- `dalvik.vm.madvise.vdexfile.size`와 `odexfile.size`(100 MiB). ART는 전경 프로세스에서만 미리 읽고 배경 프로세스는 건너뛴다(T 이후). 쉬는 동안의 메모리가 아니라 앱을 여는 시간과 맞바꾸는 값이라 두었다.
- `dalvik.vm.minidebuginfo`. JIT 코드의 작은 디버그 정보로 크기는 작고, 네이티브 스택(툼스톤, ANR)의 Java 프레임을 읽는 데 쓴다.
- `heapgrowthlimit`, `heapsize`(한도일 뿐 잡는 메모리가 아니다), `heapstartsize`(첫 GC 전까지만 의미가 있고, 배경으로 간 앱은 ART가 줄인다), JIT 코드 캐시 크기(system_server의 `dalvik-jit-code-cache` 크기를 smaps로 재기 전에는 정할 근거가 없다).
- 셀 브로드캐스트 모듈(`com.android.cellbroadcastreceiver.module`, PSS 5.7 MiB). 모뎀과 TeleService가 없으니 받을 것이 없지만 APEX 안의 앱이라 APEX를 풀고 다시 묶고 서명해야 하고, 설정의 긴급 알림 항목이 그 패키지를 본다. 다음 후보다.
- Health Connect 컨트롤러(5.7 MiB). 앱이 쓰는 Health Connect API의 화면이라 둔다.

**PC에서 재야 할 것(같은 조건: Google Play 설치, 창 없음, 부팅 10분 뒤, 이 변경 앞뒤).**

- `adb shell dumpsys pinner`(앞: 에이전트와 WebView 항목, 뒤: 비어 있음)와 `grep -E 'Mlocked|Unevictable' /proc/meminfo`.
- `dumpsys meminfo -s system`의 TOTAL PSS와 `.apk mmap`, `.odex mmap`, Dalvik Heap.
- `pidof webview_zygote`가 WebView를 쓰기 전에는 비어 있고, WebView를 쓰는 앱(로그인 화면 등)을 연 뒤 생기는지. 그 첫 화면이 열리는 시간.
- `ps -A | grep -E 'dynsystem|devicediagnostics'`가 비어 있는지.
- `dsa memory`의 게스트 사용과 유휴 회수 뒤 값, vmmem 상주.
- 설정 앱과 앱 하나를 쓸 때 끊김이 늘지 않는지(GC가 잦아진 몫).
- CI: Image test의 boot check가 `pinner-first boot.txt`, `pinner-second boot.txt`를 남기고 고정된 파일이 있으면 실패한다. 메모리 측정은 `memory-pinner.txt`와 힙 설정 줄에 곱을 더한다.

## R42. 호스트 가시 메모리를 복사하지 않고 게스트와 렌더러가 같은 페이지를 쓰는 길 (FR-4, PR-3, NFR-1, NFR-2)

**질문.** Hyper-V에는 virtio-gpu의 blob도 goldfish의 직접 매핑도 없어서, gfxstream은 호스트 가시 메모리를 게스트 사본으로 흉내 내고 스트림으로 복사한다(patches/0003, guest/mesa 0005, 0007, 0010, 호스트 0020, R29, R31, R33). Microsoft의 닫힌 라이브러리(dxg 경로의 `libd3d12`, `libdxcore`) 없이, 호스트 렌더러와 게스트가 같은 물리 페이지를 보게 해서 이 복사를 없앨 수 있는가.

**기준.** 문서와 소스만 읽었다. 이 PC에서 빌드하거나 VM을 띄우지 않았고, 설치된 DSA와 바탕 화면은 건드리지 않았다. 읽기만 한 명령 하나: `vulkaninfo`(소유자 PC, 창 없음).

| 자료 | 판 |
|---|---|
| HCS 스키마 참조(`Devices`, `SharedMemoryConfiguration`, `SharedMemoryRegion`, `SharedMemoryRegionInfo`, `Properties`, `System_PropertyType`, `VirtualPMem*`, `VirtualSmb*`, `VirtualMachine_Memory`, 스키마 판과 Windows 판의 표) | learn.microsoft.com, 2026-11-13에 읽음 |
| hcsshim `internal/hcs/schema2/shared_memory_region.go` | `main`, 2026-11-13 |
| templarsco/LookingGlass PR #5, #6, #8(HCS 공유 메모리로 만든 IVSHMEM, 2026-09-29 실행, 10-05 병합) | GitHub, 2026-11-13 |
| Win32 `VirtualAlloc`(`MEM_RESET`), `DiscardVirtualMemory`, `OfferVirtualMemory`, D3D12 `OpenExistingHeapFromFileMapping` | learn.microsoft.com |
| gfxstream 호스트 `host/vulkan/VkDecoderGlobalState.cpp`, `host/features/include/gfxstream/host/Features.h` | `d047a572`(`dsa/graphics/fetch.sh`의 고정 리비전) |
| mesa `src/gfxstream/guest/vulkan_enc/ResourceTracker.cpp`, `HostVisibleMemoryVirtualization.h` | `224e91e3`(같은 스크립트) |
| crosvm `src/crosvm/cmdline.rs`, `vm_memory/src/guest_memory.rs`, `devices/src/virtio/vhost_user_frontend/` | `b1aa4d87`(`dsa/host/platform/linux/crosvm/versions.env`) |
| WSL 커널 `arch/x86/configs/config-wsl` | `linux-msft-wsl-6.18.54.1` |
| Apple `VZCustomVirtioDevice`, `VZVirtioSharedMemoryRegionConfiguration`, `VZVirtioSharedMemoryRegion.mapMemory` | developer.apple.com, macOS 27.0 |
| 소유자 PC의 `vulkaninfo` | Windows 11 Pro 26300, Intel Arc 101.9150, NVIDIA RTX 4050 Laptop 610.91 |

### 결론

가능하다고 본다. 문서로 서는 길이 Windows, Linux, macOS(27부터) 모두에 하나씩 있고, 셋 다 같은 모양(VM을 만들 때 정한 고정 영역 하나, 그 안을 호스트가 나눠 주는 할당기, 게스트의 작은 커널 드라이버)으로 맞출 수 있다. 다만 Windows에서 가장 중요한 두 가지(DSA의 VM에서 그 영역이 실제로 보이는지, 해제한 페이지가 호스트 RAM으로 돌아가는지)는 문서로 서지 않으므로 프로토타입이 먼저다. 첫 단계는 아래 "프로토타입 1"이다.

### 1. Windows: HCS가 VM에 붙이는 공유 메모리

HCS에는 바로 이 목적의 장치가 문서에 있다.

1. 스키마. `VirtualMachine.Devices.SharedMemory`는 `SharedMemoryConfiguration`(2.1)이고 `Regions`(배열, 2.1)를 가진다. `SharedMemoryRegion`은 `SectionName`(string), `StartOffset`(uint64), `Length`(uint64), `AllowGuestWrite`(bool), `HiddenFromGuest`(bool)이다(모두 2.0. hcsshim의 Go 정의는 `StartOffset`, `Length`를 int32로 둔다). 실행 중인 VM의 속성(`Properties`)에는 `SharedMemoryRegionInfo`(배열, 2.1: `SectionName`, `GuestPhysicalAddress`)가 있고, `System_PropertyType`에 `"SharedMemoryRegion"`(2.1)이 있어 속성 질의로 그 영역의 게스트 물리 주소를 얻는다. 스키마 2.0, 2.1은 Windows 10 1809 SDK부터이므로 DSA가 쓰는 2.3 문서(`vm.rs`)에 넣을 수 있다. 필드 설명은 문서에 비어 있다. 곧 "이름 있는 섹션 객체를 VM의 물리 주소 공간에 붙인다"는 것은 이름에서 읽은 것이고, 아래 3이 실험으로 보인 것이다.
2. 섹션. `SectionName`은 이름 있는 섹션(`CreateFileMappingW(INVALID_HANDLE_VALUE, ..., PAGE_READWRITE | SEC_COMMIT, ..., L"Global\\...")`, 페이지 파일 기반)이다. 같은 섹션을 렌더러가 `MapViewOfFile`로 매핑하면 렌더러, VM 작업자, 게스트가 같은 물리 페이지를 본다. VM은 `dsa-hostd`(SYSTEM)가 만들고 렌더러 `dsa-gfx`는 사용자 세션에서 돌므로, 서비스가 섹션을 만들고 DACL을 SYSTEM과 그 사용자로 좁힌 뒤, 핸들을 렌더러에 `DuplicateHandle`로 넘기는 것이 맞다(이름으로 찾게 두지 않는다).
3. 실제로 된 기록(DSA가 재지 않은 제3자 실험). LookingGlass PR #5, #6, #8은 Windows Server 2025와 Windows 11 Enterprise LTSC(둘 다 10.0.26100, 중첩 Hyper-V)에서 HCS가 만든 VM에 `SharedMemory` 영역을 붙였다. 결과: "the PC and the guest see each other's writes", 모든 페이지의 무늬를 게스트가 읽었고 양쪽 쓰기가 서로 보였다. 영역은 VM의 RAM 바로 뒤(두 게스트 모두 `0x108000000`, RAM 끝 `0x107ffffff`)에 놓였고 펌웨어는 그것을 RAM이 아닌 예약 메모리로 알렸다. 32 MiB와 128 MiB로 시험했다. HCS가 알린 주소 값은 "페이지 번호처럼 보이는 값"이었다. 막힌 것: 실행 중인 VM에는 영역을 더할 수 없었다(0x80070032), 물리로 받친 메모리(`AllowOvercommit: false`)로는 VM이 만들어지지 않았다(0x80070032), 게스트가 다시 시작하면 Dynamic Memory 컨트롤러가 리셋 뒤 실패했다(0x8007054F, `ResetFailed`). 게스트는 Windows였다. DSA는 이미 `AllowOvercommit: true`이고 `StopOnReset: true`이므로 뒤의 둘은 DSA에 걸리지 않을 것으로 본다. 첫째 때문에 영역 크기는 VM을 만들 때 정한다.
4. 다른 HCS 장치는 맞지 않는다.
   - `VirtualPMem`(PR #636). 장치는 `HostPath`의 VHD 파일을 매핑한다(`Vhdx`, `Vhd1`). 호스트가 같은 파일을 쓰기 가능하게 따로 매핑할 수 있는지, 그때 두 매핑이 같은 페이지인지는 문서에 없다. VHD 파일은 VM 작업자와 VHD 드라이버가 열어 쥐고, 페이지가 파일이므로 쓴 페이지는 디스크로 내려간다. GPU 메모리에 디스크 쓰기가 붙는 셈이라 버린다.
   - `VirtualSmb.DirectFileMappingInMB`, `VirtualSmbShareOptions.VmSharedMemory`(2.1). 이름이 공유 메모리를 말하지만 VSMB 클라이언트는 Windows 게스트용이고 Linux 게스트에는 없다.
   - `Plan9`(2.1)는 파일 프로토콜이고 매핑 창이 없다. WSL의 virtio-fs DAX는 WSL 커널에 `CONFIG_VIRTIO_FS=y`, `CONFIG_FUSE_DAX=y`가 있지만, 공개 스키마의 `Devices`에 virtio-fs 장치가 없다(필드: ComPorts, VirtioSerial, Scsi, VirtualPMem, NetworkAdapters, VideoMonitor, Keyboard, Mouse, HvSocket, EnhancedModeVideo, GuestCrashReporting, VirtualSmb, Plan9, Battery, FlexibleIov, SharedMemory, VirtualPci). 문서에 없는 장치는 쓰지 않는다.
   - `MappedVirtualDisk`는 컨테이너용 게스트 에이전트(GCS)의 디스크 붙이기이고 메모리 공유가 아니다.
   - VMBus GPADL. 게스트가 제 메모리를 호스트에 보이는 방식이지만 호스트 쪽은 커널 모드 VSP나 VM 작업자 안의 장치만 받는다. 제3자가 사용자 모드에서 채널을 내는 공개 API가 없다. 게스트 쪽 `CONFIG_UIO_HV_GENERIC=m`은 있어도 짝이 없다.
5. 게스트 물리 주소를 게스트에 알리기. 주소는 VM을 만든 뒤 속성 질의로 나오므로 만들 때 정하는 커널 명령줄에는 넣을 수 없다. 게스트가 예약 범위를 스스로 찾거나(LookingGlass의 방법), 부팅 뒤 제어 채널로 받는다. DSA는 후자가 맞다: 이미 서비스와 `dsa-channeld`가 있고, 실행 중 메모리 늘리기(R12)가 RAM 끝 근처를 바꿀 수 있어 "RAM 바로 뒤"라는 가정에 기대지 않는 것이 낫다.

### 2. 호스트: 그 영역을 Vulkan 메모리로 들이기

1. 확장. `VK_EXT_external_memory_host`는 호스트 포인터를 `VkImportMemoryHostPointerInfoEXT`(`VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT`)로 `VkDeviceMemory`가 되게 한다. 포인터와 크기는 `minImportedHostPointerAlignment`의 배수여야 하고, 받을 수 있는 메모리 형식은 `vkGetMemoryHostPointerPropertiesEXT`가 그 포인터마다 알려 준다.
2. 소유자 PC(`vulkaninfo`). Intel Arc(드라이버 101.9150)와 NVIDIA RTX 4050 Laptop(610.91) 모두 확장이 있고 `minImportedHostPointerAlignment = 0x1000`(4 KiB)이다. Arc는 힙 하나(17.96 GiB)에 형식 셋(`DEVICE_LOCAL`, `DEVICE_LOCAL|HOST_VISIBLE|HOST_COHERENT`, 그리고 `HOST_CACHED`까지)이다. NVIDIA는 VRAM 힙(5.78 GiB)과 시스템 힙(15.76 GiB)에 형식 다섯이고, 호스트 가시 형식은 시스템 힙의 `HOST_VISIBLE|HOST_COHERENT`, `HOST_VISIBLE|HOST_COHERENT|HOST_CACHED`와 VRAM 힙의 `DEVICE_LOCAL|HOST_VISIBLE|HOST_COHERENT`(BAR)다. 섹션 뷰 포인터에 대해 어느 형식 비트가 돌아오는지는 실행해야 안다.
3. 다른 Windows 기기. gpuinfo.org의 Windows 보고에서 이 값은 4096이 973대, 65536이 29대, 16이 3대, 0이 2대다(제조사별로 나뉜 표는 얻지 못했다). AMD는 소유자 PC에 없어 확인하지 못했다. gfxstream 게스트는 큰 할당을 이미 `kLargestPageSize`(64 KiB)로 맞추므로 65536인 드라이버도 받는다.
4. gfxstream에 이미 있는 것. 호스트의 `on_vkAllocateMemory`에는 내보내는 호스트 가시 할당을 위한 세 갈래가 있다. `SystemBlob`(shmem을 만들고 그 포인터를 호스트 포인터로 들임), `ExternalBlob`(드라이버 메모리를 Win32 핸들이나 fd로 내보냄), `VulkanAllocateHostMemory`("allocates host private memory and uses VK_EXT_external_memory_host": `minImportedHostPointerAlignment`로 맞춘 `PrivateMemory`를 들이고, `vkGetMemoryHostPointerPropertiesEXT`가 허락하지 않는 형식이면 허락하는 첫 형식으로 바꾼다). 마지막 기능은 `vkCreateBuffer`에 `VkExternalMemoryBufferCreateInfo(HOST_ALLOCATION)`도 붙인다(버퍼를 들인 메모리에 묶으려면 스펙이 요구한다). 곧 DSA가 할 일은 `PrivateMemory` 대신 공유 영역에서 잘라 낸 포인터를 쓰는 것이다. 이미지는 그 구조체를 받지 않으므로, 호스트 가시 메모리에 묶이는 선형 이미지는 아래 위험 4로 간다.
5. 블롭 경로가 하는 것(비교). crosvm과 virtio-gpu에서는 게스트가 `vkGetMemoryHostAddressInfoGOOGLE`로 호스트 할당의 `hostmemId`를 받고, `VIRTGPU_BLOB_MEM_HOST3D`, `MAPPABLE`인 블롭을 그 id로 만든 뒤 DRM으로 매핑한다(`createCoherentMemory`). 호스트는 `vkGetBlobInternal`에서 그 할당의 호스트 주소를 `ExternalObjectManager::addMapping`에 올리고, VMM이 그 주소를 virtio-gpu의 공유 메모리 창에 그때그때 매핑한다. goldfish에서는 `vkMapMemoryIntoAddressSpaceGOOGLE`가 `mapUserBackedRam(gpa, hva, size)`로 호스트 주소를 게스트 물리 주소에 매핑한다. 두 경로 모두 "하이퍼바이저가 임의의 호스트 주소를 실행 중에 게스트에 매핑한다"에 기댄다. HCS에는 그것이 없다. 그래서 방향을 뒤집는다: 매핑은 처음 한 번 고정하고, 호스트가 그 안에서 할당한다. 이 방식이면 HOST_COHERENT는 호스트 형식의 것을 그대로 알린다(`usingDirectMapping()`이 참이 되어 0005, 0007, 0010의 사본, 다시 읽기, 해시가 모두 꺼진다). 게스트는 이미 할당을 16 MiB 덩어리(`kDefaultHostMemBlockSize`)로 받아 그 안을 나눠 쓰므로(`CoherentMemory::subAllocate`), 호스트가 들이는 단위는 덩어리 하나다.
6. D3D12. `ID3D12Device3::OpenExistingHeapFromFileMapping`(Windows 10 20348부터)은 파일 매핑에서 시스템 메모리 힙을 만든다. 그러나 문서가 "special-purpose diagnostic heap"이라 하고, gfxstream은 호스트 Vulkan으로 그리며, 그 힙을 Vulkan에 넘기는 공유 핸들이 있는지 문서에 없다. Vulkan 드라이버가 섹션 뷰 포인터를 거절할 때의 마지막 후보로만 둔다.

### 3. 게스트: 영역을 매핑하는 드라이버와 mesa의 변경

1. 커널. 영역은 RAM이 아닌 예약 범위로 온다. DSA 커널(`config-wsl` 6.18.54.1)은 `CONFIG_DEVMEM=y`, `CONFIG_STRICT_DEVMEM=y`, `CONFIG_IO_STRICT_DEVMEM=y`다. 드라이버가 범위를 잡지 않은 동안 루트는 `/dev/mem`으로 RAM이 아닌 범위를 읽을 수 있으므로 프로토타입은 커널을 바꾸지 않고 시험할 수 있다. 제품에서는 `/dev/mem`을 쓰지 않는다(모든 앱의 GPU 메모리가 한 영역에 있다). 작은 misc 드라이버(`dsa_gpumem`, 대략 300줄)를 커널에 넣는다:
   - 범위를 `request_mem_region`으로 잡고(그러면 `/dev/mem`도 막힌다) `memremap(..., MEMREMAP_WB)`으로 커널이 쓸 매핑을 둔다. struct page는 만들지 않는다(`VM_PFNMAP`, `remap_pfn_range`). ZONE_DEVICE로 만들면 1 GiB마다 16 MiB의 커널 메모리를 낸다.
   - 앱 프로세스는 `/dev/dsa-gpumem`을 열고, 호스트가 준 허가(아래)를 `ioctl`로 내밀어 그 범위만 `mmap`한다. 드라이버는 허가 표를 읽어 범위, 크기, 열쇠를 맞춰 본다.
   - 허가 표는 둘째 영역(`AllowGuestWrite: false`, 몇 페이지)에 호스트가 쓴다. 게스트는 읽기만 하므로 앱도 커널도 허가를 꾸밀 수 없다. 해제하면 호스트가 항목을 지우고, 드라이버는 그 범위의 모든 매핑을 `unmap_mapping_range`로 걷는다.
   - 렌더러가 다시 시작하면(ServedVm, R37) 호스트의 할당이 모두 사라진다. 허가 표 머리의 세대 값을 바꾸고 드라이버가 모든 매핑을 걷는다. 게스트 프로세스는 이미 재연결한다(guest/gfxstream 0001).
   - Android: `ueventd` 권한과 SELinux 레이블을 `/dev/dri`에 준하는 GPU 장치로 둔다. uio(`CONFIG_UIO=m`)는 이미지가 모듈을 싣지 않고, 프로세스마다 범위를 나눌 수 없어 쓰지 않는다.
2. mesa(gfxstream 게스트).
   - 호스트가 새 능력(예: RenderControl 확장 문자열 하나)을 알리면 `usingDirectMapping()`을 참으로 한다.
   - `createCoherentMemory`에 셋째 갈래를 더한다: `vkGetMemoryHostAddressInfoGOOGLE`의 세 값(지금은 hva, 크기, hostmemId)을 DSA 호스트에서는 영역 안 위치, 크기, 허가 번호로 읽고, 드라이버로 매핑한 포인터를 `VirtGpuResourceMapping`을 흉내 낸 작은 클래스로 감싸 `CoherentMemory`에 준다. 프로토콜 정의와 생성된 인코더는 바뀌지 않는다.
   - 사본 경로(0003, 0005, 0007, 0010)는 지우지 않는다. 영역이 없거나 차거나, 형식을 들일 수 없을 때 그 할당만 예전처럼 간다.
3. 메모리 순서. 게스트의 쓰기와 GPU의 읽기 사이에는 제출 명령이 Hyper-V 소켓으로 가는 일이 있다. x86에서는 저장 순서가 지켜지고 호스트 가시 형식은 HOST_COHERENT(GPU가 CPU 캐시를 엿본다)이므로 플러시가 필요 없다. ARM64 게스트는 소켓에 쓰기 전에 장벽이 필요하고, HCS가 ARM64에서 이 영역을 붙이는지는 알려진 것이 없다(hcsshim은 ARM64에서 vPMEM도 끈다, PR #636).

### 4. 메모리 셈과 반환 (NFR-2)

1. 지금 내는 것. 호스트 가시 할당마다 호스트의 `VkDeviceMemory`(내장 GPU에서는 호스트 RAM)와 게스트의 사본(게스트 RAM)이 한 벌씩, 그리고 렌더러의 해시(4 KiB마다 16바이트)가 있다. 공유 영역에서는 한 벌이다. 곧 이 설계는 복사와 함께 게스트 사본 몫(앱마다 매핑한 양, 수 MiB에서 수십 MiB, R29)을 줄인다. 이것은 추정이고 재지 않았다.
2. 고정 영역의 비용. `SEC_COMMIT` 섹션은 만들 때 크기 전체를 커밋으로 잡지만(페이지 파일 몫, RAM이 아니다) 물리 페이지는 처음 닿을 때 생긴다. 1 GiB 영역이면 시스템 커밋 한도에서 1 GiB가 빠진다. `SEC_RESERVE`로 만들고 쓸 때 커밋하면 이 몫이 없지만 HCS가 커밋되지 않은 섹션을 받는지는 알려지지 않았다(LookingGlass는 그런 섹션을 스스로 거절했다).
3. 해제한 페이지 돌려주기. 리눅스의 빈 페이지 보고는 게스트 RAM에만 걸리고 이 영역은 게스트 RAM이 아니다. 대신 해제를 아는 쪽은 호스트다(게스트의 `vkFreeMemory`가 스트림으로 온다). 순서: 드라이버 메모리를 놓고(들인 페이지의 고정이 풀린다) 범위를 비운다. 문서로 선 것: `VirtualAlloc(MEM_RESET)`은 "A shared view is only acceptable if it is mapped to a paging file", 곧 페이지 파일 섹션의 공유 뷰에 쓸 수 있다. `DiscardVirtualMemory`는 커밋을 두고 내용을 버리며 "may give physical RAM back to the system"(조건은 `PAGE_READWRITE`). `OfferVirtualMemory`는 작업 집합에서 빼고 페이지 파일에 쓰지 않는다. 선 것이 아닌 것: 같은 페이지를 VM 작업자의 매핑과 하이퍼바이저의 SLAT가 함께 가리킬 때 이 호출들이 실제로 RAM을 놓는지. 렌더러의 뷰에서만 빠지고 vmmem 쪽에 남을 수 있다. 이것이 가장 큰 미지수이고 프로토타입 2가 잰다. 안 되면 대안은 영역을 여러 개(예: 64 MiB 여덟 개)로 나눠 VM을 만들 때 붙이고, 빈 영역은 섹션 전체를 비우는 것인데 실행 중 붙이기가 안 되므로(1의 3) 그 뒤에도 vmmem이 쥐는지 다시 재야 한다.
4. 고정. 드라이버는 들인 호스트 포인터의 페이지를 할당이 사는 동안 고정한다. 지금의 호스트 할당도 그 동안 RAM을 쥐므로 더해지는 비용은 아니다. Doze 동안 앱이 쥔 할당도 지금과 같다. "쉬는 동안 게스트 메모리를 고정하지 않는다"는 제약은 게스트 RAM에 관한 것이고 이 영역은 게스트 RAM 밖이다.
5. 셈. 영역의 닿은 페이지는 공유 페이지라 렌더러와 vmmem의 private 어디에도 온전히 들지 않는다. `dsa memory`와 렌더러 보고(R37)는 영역의 상주 페이지를 `QueryWorkingSetEx`로 따로 세어야 한다.

### 5. Linux와 macOS

1. Linux 호스트. DSA가 싣는 crosvm은 `gpu,gfxstream` 기능을 넣어 빌드하지만(`versions.env`의 `CROSVM_FEATURES`), `crosvm.rs`는 `--gpu`를 주지 않는다. 게스트의 그래픽 스트림은 vsock으로 `dsa-gfx`에 가고 Windows와 같은 사본 경로를 탄다. 곧 지금 Linux도 복사한다. 두 길이 있다.
   - 같은 설계: crosvm `--file-backed-mapping addr=,size=,path=,rw`(게스트 물리 주소를 호스트가 정한다, 기본은 MMIO 범위)에 `dsa-gfx`가 만든 memfd를 준다. 렌더러는 같은 memfd를 `MAP_SHARED`로 매핑하고, Mesa 드라이버에는 udmabuf로 만든 dmabuf를, 그 밖에는 호스트 포인터를 들인다. 해제한 범위는 `fallocate(FALLOC_FL_PUNCH_HOLE)`로 두 매핑 모두에서 놓인다. Windows의 미지수 3이 Linux에는 없다. 주소를 호스트가 정하므로 커널 명령줄로 알릴 수 있다. crosvm은 `--pivot-root`로 가두므로 경로가 아니라 이어받은 fd(`/proc/self/fd/N`)로 넘겨야 하는지 확인이 필요하다.
   - 표준 블롭 경로: crosvm의 vhost-user 프런트엔드는 백엔드의 `SHMEM_MAP` 요청으로 fd를 장치의 공유 메모리 창에 그때그때 매핑한다(`vhost_user_frontend/handler.rs`의 `shmem_map`). `dsa-gfx`가 virtio-gpu vhost-user 백엔드가 되면 upstream의 `HOST3D` 블롭이 그대로 된다. 그러나 virtio-gpu 장치 전체(컨텍스트, 펜스, 리소스)를 `dsa-gfx`가 구현해야 하고 세 호스트가 다른 길을 가게 된다. 첫째를 권한다.
2. macOS. Virtualization.framework에 pmem이나 DAX 창이 없다(PR #636). macOS 27부터 `VZCustomVirtioDevice`가 있고, `VZVirtioSharedMemoryRegionConfiguration(regionID:size:)`로 virtio 공유 메모리 영역을 알리며, 실행 중에 `VZVirtioSharedMemoryRegion.mapMemory(_:atOffset:size:)`로 호스트 메모리를 그 영역의 위치에 매핑하고 `unmapMemory`로 걷는다. 이것은 goldfish와 같은 동적 매핑이다. 그 포인터는 VM을 가진 프로세스의 것이어야 하므로 `dsa-gfx`와 그 프로세스가 같은 공유 메모리(Mach 메모리 항목이나 `shm_open`)를 매핑해야 한다. 게스트에는 그 장치 ID의 작은 virtio 드라이버(`virtio_get_shm_region`)가 필요하고, `dsa_gpumem`의 둘째 입구로 둔다. MoltenVK의 `VK_EXT_external_memory_host` 지원과 정렬(Apple 실리콘의 16 KiB 페이지)은 확인하지 못했다. macOS 26 이하는 지금처럼 복사한다.

### 프로토타입이 필요한 것 (차례대로)

1. **프로토타입 1: DSA의 VM에서 영역이 보이고 맞는가.** 소유자 PC(26300)에서 dispatching session이 한다. 서비스의 숨은 설정으로 64 MiB `SEC_COMMIT` 섹션과 4 KiB 허가 섹션(`AllowGuestWrite: false`)을 만들어 `Devices.SharedMemory.Regions`에 넣고, 만든 뒤 `SharedMemoryRegion` 속성을 질의해 로그에 남긴다. 게스트에서 `adb root`로 `/proc/iomem`과 부팅 로그의 e820 표를 보고, `/dev/mem`으로 호스트가 쓴 무늬를 읽고 쓴다. 볼 것: `LinuxKernelDirect` 부팅에서 예약 범위로 오는가, 주소 값의 단위, 양방향 일관성, 읽기 전용 영역에 쓰면 어떻게 되는가, 게스트 `memcpy` 대역폭(가로채는 MMIO라면 수십 MB/s, SLAT 매핑이면 수 GB/s), 실행 중 메모리 늘리기(R12)와 함께 되는가.
2. **프로토타입 2: 해제한 페이지가 돌아오는가.** 같은 VM에서 게스트가 256 MiB를 건드리고, 렌더러 쪽 뷰에 `MEM_RESET`, `DiscardVirtualMemory`, `OfferVirtualMemory`를 각각 건 뒤, vmmem과 렌더러의 `QueryWorkingSetEx`, 시스템 가용 메모리, RAMMap의 공유 페이지를 앞뒤로 잰다.
3. **프로토타입 3: 드라이버가 섹션 뷰를 들이는가.** 작은 호스트 도구로 섹션 뷰의 16 MiB 조각마다 `vkGetMemoryHostPointerPropertiesEXT`를 부르고 Intel Arc와 NVIDIA에서 돌아오는 형식 비트를 적는다. 들인 버퍼로 `vkCmdCopyBuffer`와 셰이더 쓰기를 하고 게스트(`/dev/mem`)에서 결과를 읽는다. AMD는 CI나 다른 기계가 필요하다.
4. **통합.** 호스트 패치(영역 할당기, `on_vkAllocateMemory`의 `VulkanAllocateHostMemory` 갈래를 영역으로, `vkGetMemoryHostAddressInfoGOOGLE`의 답, 허가 표, 해제와 비우기, 영역 할당에는 0020의 해시를 두지 않음), guest/mesa 패치(셋째 갈래), 커널 드라이버, SELinux, 서비스의 섹션과 핸들 넘기기, R29의 `readback_latency_test.cpp`와 같은 모형 시험(전송량 0을 확인), FR-4의 실기 측정(`app.summary waited=`).

### 위험

1. 영역이 DSA의 VM(`LinuxKernelDirect`, 스키마 2.3, Windows 11 클라이언트)에서 보이지 않을 수 있다. 공개된 성공은 Windows 게스트, 중첩 Hyper-V, 26100뿐이다.
2. 해제한 페이지가 vmmem에 남으면 영역이 앱을 닫아도 줄지 않는다. 그러면 NFR-2와 맞지 않으므로 기본으로 켤 수 없다.
3. 영역 크기는 VM을 만들 때 정한다. 크면 커밋 한도를, 작으면 사본 경로로 돌아가는 할당을 낳는다.
4. 형식과 이미지. 드라이버가 섹션 뷰에 일부 형식만 허락하거나(특히 NVIDIA의 BAR 형식), 호스트 가시 메모리에 선형 이미지를 묶는 앱이 있으면 그 할당은 사본 경로로 가야 한다. 형식 하나를 덩어리 단위로 나눠 쓰므로, 같은 덩어리에 버퍼와 이미지가 섞이지 않게 게스트 할당기를 나눠야 할 수 있다.
5. 보안. 한 영역을 모든 앱이 나눠 쓴다. 허가 표와 드라이버의 범위 검사, 해제 뒤 비우기(다음 할당에 앞 앱의 내용이 보이지 않게)가 빠지면 앱 사이에 GPU 메모리가 샌다.
6. 렌더러 다시 시작과 GPU 리셋. 영역은 렌더러보다 오래 산다. 세대를 바꿔 매핑을 걷는 일이 늦으면 게스트가 놓인 범위에 쓴다(호스트에는 해가 없고 그 앱의 그림이 깨진다). 장치를 다시 만들 때(0021) 살아 있는 덩어리를 다시 들여야 한다. 내용은 영역에 남으므로 지금보다 낫다.
7. ARM64 Windows. 이 장치가 되는지 알려진 것이 없다. 안 되면 ARM64는 사본 경로에 남는다.

### 추정

프로토타입 1-3은 3-5일(대부분 PC에서 재는 시간). 셋이 모두 되면 Windows 통합(호스트 패치, mesa 패치, 커널 드라이버, 서비스, 시험)이 2-3주, Linux(`--file-backed-mapping`과 memfd)가 1주, macOS 27이 1-2주다. 프로토타입 2가 실패하면 Windows는 고정 영역 하나로는 안 되고, 다른 반환 수단을 찾기 전에는 설정 뒤에 둔다.

### 결정

이 절은 조사다. 설계, 영역 크기, 기본값은 프로토타입 1-3의 결과를 보고 소유자가 정한다. SPEC과 INTENT는 바꾸지 않았다.

### 구현 1: 동영상 그림 (2026-11-15, PR-7)

소유자가 2026-11-15에 공유 메모리를 동영상 그림부터 넣기로 정했고 SPEC에 PR-7(`Agreed`)을 더했다. 같은 날 소유자 PC(Intel Arc와 RTX 4050 노트북, Windows 11)에서 4K AV1(3840x1920, NV12 한 장 약 11 MB)이 8-16 fps였고, 장마다 디코딩 5 ms, GPU에서 꺼내기 5 ms, 게스트가 가져가기를 기다리기 약 54 ms, 보내기 약 62 ms였다(`dsa-wm.log`의 `video:` 줄). 아래는 그래픽(gfxstream) 경로가 아니라 동영상 경로에 위 1과 3의 모양을 적용한 것이다. 이 PC에서 빌드하거나 돌리지 않았다. 확인은 CI와 소유자 PC의 실기에서 한다.

1. 영역. 서비스(`dsa-hostd`)는 VM을 만들기 전에 페이지 파일 기반 섹션 `Global\DSA-VideoPictures-<사용자 SID>`(기본 64 MiB, `video_shared_memory_mb`, 0이면 없음)를 만들고(`SEC_COMMIT`, DACL은 SYSTEM, `S-1-5-83-0`, 그 사용자), 머리(`DSAVPIC1`, 부팅마다 새 id, 길이)를 쓴 뒤, HCS 문서의 `Devices.SharedMemory.Regions`에 `AllowGuestWrite: false`로 넣는다(`picture_region.rs`, `vm.rs`). HCS가 그 문서를 거절하면 영역 없이 다시 만든다. VM이 시작되면 `{"PropertyTypes":["SharedMemoryRegion"]}` 질의의 `SharedMemoryRegionInfo`에서 주소를 읽어, 제어 데몬이 핸드셰이크를 마칠 때 `GuestSharedMemory`로 보낸다(`GuestLauncher::shared_memory`). 섹션 핸들은 R42 1의 2가 권한 `DuplicateHandle` 대신 이름과 좁힌 DACL로 연다. 창 관리자(`dsa-wm`)가 사용자 세션에서 따로 뜨고, 이름에 SID가 들어 있어 다른 사용자가 열 수 없기 때문이다.
2. 주소의 단위. 위 1의 3에서 HCS가 알린 값이 "페이지 번호처럼 보였다"고 했으므로, 서비스는 값을 그대로 넘기고 게스트 드라이버가 그 값과 그 값을 페이지 번호로 본 주소 둘 중 머리가 있는 쪽을 고른다. 후보는 페이지 정렬이고 게스트 RAM과 겹치지 않아야 한다(`region_intersects`).
3. 게스트 커널. `patches/dsa-shared-memory.patch`의 `drivers/misc/dsa_shared_memory.c`(`CONFIG_DSA_SHARED_MEMORY=y`). init이 `/sys/module/dsa_shared_memory/parameters/video_pictures`에 `0x<주소>,<길이>`를 쓰면 그 범위를 `request_mem_region`으로 잡고, `/dev/dsa_video_pictures`가 그 범위만 읽기 전용으로 `remap_pfn_range`(`VM_PFNMAP`, struct page 없음)한다. 크기는 ioctl 하나(`_IOR('D', 0x50, __u64)`)로 알린다. 한 부팅에 첫 값만 받는다. R42 3의 1이 말한 허가 표와 앱마다의 범위 검사는 없다. 이 영역은 앱이 아니라 코덱 HAL 하나(SELinux `mediacodec`)만 열기 때문이다. 그래픽 경로에 쓸 때는 다시 필요하다.
4. 게스트 사용자 공간. `dsa-channeld`가 `GuestSharedMemory`를 받아 `vendor.dsa.video_pictures`를 정하고, `dsa-memory.rc`가 그 값을 커널에 쓴다. 속성은 데몬만, 매개변수는 init만 쓸 수 있다(`memory.cil`, `channeld.cil`). 코덱 HAL은 장치를 한 번 매핑하고(`picture_region.cpp`), 디코더를 열 때 머리의 id를 `VideoDecoderOpen.picture_region_id`로 보낸다.
5. 호스트의 고리. 창 관리자는 첫 스트림이 열릴 때 섹션을 이름으로 열어 매핑하고, 머리의 id가 게스트가 보낸 id와 같을 때만 그 스트림의 그림을 슬롯으로 보낸다(`VideoDecoderOpened.shared_pictures`). Media Foundation 디코더는 스테이징 텍스처에서 슬롯으로 바로 쓴다(복사 한 번, 지금의 "GPU에서 꺼내기"). 메시지는 `VideoFrame.slot`, `slot_offset`만 싣는다. 슬롯은 64 KiB 단위의 첫 맞춤 할당이고, 스트림마다 넷까지다(`dsa_host_core::video_slots`). 게스트가 `VideoSlotReturned`로 돌려줄 때까지 호스트는 그 슬롯을 쓰지 않는다. 패킷을 디코딩하기 전, 스트림이 셋 이상 쥐고 있으면 최대 200 ms 돌려받기를 기다리고, 그래도 자리가 없으면 그 그림만 메시지로 보낸다. 연결이 끝나면 그 연결의 슬롯이 모두 돌아온다.
6. 게스트의 복사. 앱의 출력 버퍼는 앱 서피스의 `IGraphicBufferAllocator`가 게스트 RAM에서 주므로, 슬롯을 앱 버퍼로 넘길 수 없다(gralloc이 이 영역에서 할당하지 않는다). 그래서 HAL은 슬롯에서 앱 버퍼로 한 번 복사한다. 지금도 메시지에서 한 번 복사하므로 게스트의 복사 수는 같고, 소켓을 지나는 복사(호스트 직렬화, hvsocket, 게스트 역직렬화)가 없어진다. 슬롯은 그 프레임의 마지막 사본이 사라질 때(쓰였든, 플러시로 버려졌든) 돌아간다.
7. 메모리(NFR-1, NFR-2). 마지막 스트림이 끝나면 창 관리자가 닿았던 슬롯 범위에 `DiscardVirtualMemory`를 걸고, 뷰를 놓는다. VM이 멈추면 서비스가 섹션을 닫는다. 위 4의 3과 위험 2(VM 작업자가 그 페이지를 놓는지)는 그대로 미지수이고, PR-7의 수동 기준이 잰다.
8. 통계. `video:` 줄은 슬롯으로 간 그림이 있으면 "N in shared memory, M in messages, waiting for the guest to give slots back X ms a packet"을 붙이고, 메시지로 간 그림이 없으면 "waiting for the guest to take a picture"와 "send"를 싣지 않는다.

확인하지 못한 것: 위 "프로토타입 1"의 모든 항목(DSA의 VM에서 영역이 보이는지, 주소의 단위, 게스트 `memcpy` 대역폭), 해제한 페이지가 vmmem에서 돌아오는지(프로토타입 2), 커널 드라이버의 빌드(CI만), 4K60 58 fps(실기).

### 구현 2: 그래픽 경로 (2026-11-15, PR-7)

소유자가 2026-11-15에 같은 공유 메모리를 그래픽 경로로 넓히기로 정했다. 같은 날 소유자 PC에서 Dragon Ball Legends의 약관 화면 뒤 `UnityGfxDeviceWorker` 스레드가 CPU 70-90%를 썼고, simpleperf로 보면 66.9%가 `vulkan.ranchu.so`의 `dsa::shadowBlockHash`(호스트 가시 사본의 바뀐 곳 찾기), 12.3%가 `memmove_avx2`였다. 아래는 위 2와 3의 설계를 그래픽 경로에 적용한 것이다. 사본 경로의 해시를 커널의 쓰기 추적으로 바꾸는 일은 소유자가 따로 떼어 먼저 넣었다(PR #792, guest/mesa 0014). 영역의 할당은 사본이 없으므로 추적도 하지 않고, 쓰기 추적은 영역 밖 할당의 사본 경로가 쓴다. 이 PC에서 빌드하거나 돌리지 않았다. 패치가 기존 패치 위에 붙는지는 `git apply --check`로, Rust는 `scripts/compile-check.ps1`로만 확인했다.

1. 영역 둘. 서비스는 VM을 만들기 전에 섹션 둘을 만든다. `Global\DSA-GraphicsMemory-<SID>`(데이터 영역, 기본 256 MiB, `graphics_shared_memory_mb`, 0이면 없음, `AllowGuestWrite: true`)와 `Global\DSA-GraphicsGrants-<SID>`(허가 표, 2 MiB 단위, `AllowGuestWrite: false`)다. 섹션 DACL은 동영상 영역과 같다. 허가 표의 머리는 `DSAGRNT1`, 영역 id, 데이터 길이, 단위(64 KiB), 확인 칸 크기, 세대, 다음 순번이다(`dsa_host_core::graphics_memory`, `graphics_region.rs`). 렌더러가 아직 쥔 섹션을 다음 부팅에 다시 쓰면 서비스가 허가 표를 지우고 데이터 영역을 0으로 채운 뒤 버린다. HCS가 영역을 받지 않으면 그래픽 영역부터 빼고 다시 만들고, 그래도 안 되면 동영상 영역도 뺀다. 속성 질의로 두 주소를 얻으면 `GuestSharedMemory` 둘(`graphics_grants`, `graphics_memory`)을 보낸다. 프로토콜 정의는 그대로이고 이름만 늘었다.
2. 허가와 놓기. 허가 표의 항목 i는 데이터 영역의 i번째 64 KiB에서 시작하는 허가다(열쇠, 길이, 순번, 주인). 데이터 영역의 처음 64 KiB(256 MiB일 때)는 확인 칸(64 KiB마다 u64 하나)이고 허가하지 않는다. 렌더러는 첫 맞춤으로 떼어 주고, 열쇠(64비트, 시스템 난수)를 마지막에 쓴다. 게스트 커널은 열쇠와 길이가 맞을 때만 파일에 허가를 묶고(`DSA_GRAPHICS_MEMORY_BIND`), 한 허가는 한 파일만 쥔다. 묶을 때 확인 칸에 "묶음"을 쓰고 전체 장벽 뒤에 열쇠를 다시 읽어, 사라졌으면 물러난다. 렌더러는 회수할 때 열쇠를 지우고 전체 장벽 뒤에 확인 칸을 읽는다(데커의 방식). 그래서 둘 중 하나는 반드시 상대를 본다. 커널은 놓을 때(앱의 해제, 파일 닫힘) 그 범위의 매핑을 모두 걷고(`unmap_mapping_range`) 확인 칸에 "놓음"을 쓴다. 렌더러는 "놓음"을 본 범위만 0으로 채우고 버린 뒤(`DiscardVirtualMemory`) 다시 떼어 준다. 이 일은 렌더러의 정리 스레드(1초마다)나 다음 할당에서 한다. 디코더의 잠금을 쥔 채 큰 범위를 지우지 않기 위해서다. 페이지는 매핑할 때가 아니라 폴트에서 묶음을 다시 확인하고 넣는다(`vmf_insert_pfn`). 그래서 놓은 뒤에는 어떤 매핑도 남지 않는다. 렌더러가 다시 시작하면 표에 남은 허가를 모두 회수하고, 게스트가 쥔 것은 놓을 때까지 기다린다. 순번은 표에 있어 다시 쓰지 않는다. 할당기와 게스트 쪽은 `dsa/graphics/include/dsa_graphics_memory.h`, 시험은 `tests/graphics_memory_test.cpp`(가짜 영역)다.
3. 호스트 패치 0037. 게스트가 장치마다 한 번 메모리 없이 `vkGetMemoryHostAddressInfoGOOGLE`을 부르면 렌더러는 그 장치가 영역을 매핑한다고 적고 영역 id와 길이로 답한다. 그 뒤 그 장치의 호스트 가시 `vkAllocateMemory`는 허가를 떼어 `VK_EXT_external_memory_host`로 들인다. 할당마다 `vkGetMemoryHostPointerPropertiesEXT`로 그 형식을 받는지 묻고, 받지 않거나, 영역이 찼거나, 이미지 전용 할당이거나(이미지는 들인 호스트 메모리에 묶을 수 없다), `minImportedHostPointerAlignment`가 64 KiB의 약수가 아니면 그 할당만 복사 경로로 간다. 까닭마다 렌더러 로그에 한 번 쓴다. 버퍼 전용 할당은 힌트이므로 떼고 들인다. 그 장치의 버퍼는 `VkExternalMemoryBufferCreateInfo(HOST_ALLOCATION)`를 단다. 메모리의 허가는 같은 장치의 같은 메모리를 물을 때만 답한다. 플러시는 영역 메모리의 바이트를 복사하지 않고, 다시 읽기는 크기 0을 보낸다. `rcUpdateColorBufferDMA`와 `rcReadColorBufferDMA`의 DMA 주소에 꼬리표(`0xD5A`로 시작)가 있으면 영역 안 위치로 읽고, 그 범위가 부른 프로세스(`RenderThreadInfo::m_puid`)의 살아 있는 허가 안에 있을 때만 읽고 쓴다. 렌더러는 GL 확장 문자열에 `ANDROID_EMU_dsa_shared_graphics_memory`를 단다. Win32 핸들 가져오기(D3D12 힙)는 두지 않았다. 소유자 PC의 두 드라이버가 호스트 포인터를 받고(위 2의 2), 받지 않는 드라이버는 할당마다 복사 경로로 가기 때문이다.
4. 게스트 mesa 패치 0015(쓰기 추적의 0014 다음). 할당 전에 장치마다 한 번 위의 물음을 보내고, 커널의 영역 id, 길이와 맞을 때만 영역을 쓴다. 호스트가 영역에 둔 할당은 커널로 매핑한 페이지를 앱에 준다. 그 할당은 사본, 해시, 제출 때의 플러시, 기다릴 때의 다시 읽기에 들지 않고, 앱이 부른 `vkFlushMappedMemoryRanges`도 바이트를 싣지 않는다. 해제할 때는 매핑을 풀고 커널에 놓는다고 한 뒤 호스트에 알린다. gralloc 버퍼의 CPU 업로드와 다시 읽기는 장치마다 받은 준비 허가(1 MiB 단위로 키운다)에 평면을 바로 채우거나 받아, DMA 호출로 보낸다. hwcomposer는 Vulkan 장치가 없으므로 프로세스 파이프로 준비 허가를 청한다(`DSG1`, `dsa_gfx_backend.cpp`). 호스트가 확장을 알리지 않거나 장치가 없거나 허가가 작으면 예전처럼 스트림으로 보낸다.
5. 게스트 커널. 같은 패치(`dsa-shared-memory.patch`)에 `drivers/misc/dsa_graphics_memory.c`를 더했다. init이 `/sys/module/dsa_graphics_memory/parameters/graphics_memory`에 `0x<표 주소>,<길이>,0x<데이터 주소>,<길이>`를 쓰면 표의 머리가 있는 쪽(바이트 주소나 페이지 번호)을 고른다. 두 범위는 게스트 RAM 밖이어야 한다. 데이터 영역 전체를 `memremap(..., MEMREMAP_WB)`해 두어 확인 칸을 쓰고 메모리 형식(write-back)을 정한다. struct page는 없다. 장치 `/dev/dsa_graphics_memory`는 `gpu_device`로 레이블해 GPU를 쓰는 모든 도메인이 연다. 무엇을 매핑하는지는 열쇠가 정한다. 자식 프로세스는 매핑을 물려받지 않는다(`VM_DONTCOPY`).
6. 메모리(NFR-1, NFR-2). 처음에는 섹션을 `SEC_COMMIT`로 두었다. HCS가 `SEC_RESERVE` 섹션을 받는지 몰랐기 때문이다. 아래 "측정: 섹션의 이름과 커밋"에서 HCS가 받는 것을 확인했으므로 두 섹션은 이제 크기를 예약만 하고, 허가가 쓰는 조각만 커밋한다. 물리 페이지는 게스트나 GPU가 쓸 때 생긴다. 앱이 해제하거나 끝나면 그 범위는 1초 안에 0으로 채워지고 버려진다. 사본 경로와 달리 게스트 RAM에 사본이 없다. 위 4의 3(VM 작업자가 버린 페이지를 놓는지)과 위험 2는 그대로 미지수이고 PR-7의 수동 기준이 잰다.

| 기대(재지 않았다) | 근거 |
|---|---|
| 영역 할당의 제출 한 번에 스트림으로 가는 바이트 0, 해시 0 | 사본과 `ShadowBlocks`가 없다 |
| 256 MiB 업로드 처리량이 앱의 `memcpy` 속도(수 GB/s)에 가깝다 | 같은 물리 페이지이고 SLAT 매핑이라면(프로토타입 1) |
| 할당마다 왕복 하나 더(허가 묻기) | 할당은 프레임마다가 아니다 |

확인하지 못한 것(PC와 CI에서 잴 것):

- 커널, mesa, 렌더러의 빌드와 C++ 시험(`tests/test.sh`의 `graphics_memory_test`)은 CI에서만 돈다.
- 소유자 PC에서: `dsa-hostd` 로그의 "host-visible graphics memory goes through N MiB of shared memory", 렌더러 로그의 "graphics memory: N MiB shared with the guest"와 복사 경로의 까닭, `logcat`의 "host-visible memory is mapped from N MiB the host shares", Intel Arc와 RTX 4050에서 `vkGetMemoryHostPointerPropertiesEXT`가 섹션 뷰에 돌려주는 형식, 256 MiB 업로드 처리량(영역을 켜고 끈 때), Dragon Ball Legends의 `UnityGfxDeviceWorker` CPU, 앱을 닫은 뒤 렌더러 작업 집합과 `Dozing`의 `vmmem`.
- `gpu_device`에 SELinux ioctl 허용 목록(`allowxperm`)이 걸린 도메인이 있으면 그 도메인은 묶기(`0x4452`)가 막혀 복사 경로로 간다. 확인할 것: 앱의 `logcat`에 "the kernel would not map a grant".
- ARM64 Windows는 HCS가 이 영역을 붙이는지 알려진 것이 없다(위험 7). 붙이지 않으면 복사 경로다.

### 측정: 섹션의 이름과 커밋 (2026-11-15, PR-7)

질문. HCS 문서에 섹션을 어떤 이름으로 적어야 VM이 시작하는가. `SEC_RESERVE` 섹션을 HCS가 받는가, 받으면 커밋은 언제 얼마나 잡히고 언제 돌아오는가.

방법. 소유자 PC(Windows 11 build 26300)에서 DSA가 설치한 커널로 부팅하는 시험용 VM을 HCS로 만들고, 섹션 하나를 `Devices.SharedMemory.Regions`에 붙였다. 각 단계 뒤 3초에 `GetPerformanceInfo`의 CommitTotal을 읽었다. 이 PC의 잡음은 약 +-300 MiB다.

결과.

1. 이름. `SectionName`을 Win32 이름 `Global\X`로 적으면 `HcsStartComputeSystem`이 0x800700A1("the specified path is invalid")로 실패한다. 오류는 Microsoft Dynamic Memory Controller가 낸다. 같은 객체를 커널 경로 `\BaseNamedObjects\X`로 적으면 시작한다. 속성 질의는 `SharedMemoryRegionInfo`에 그 이름과 `GuestPhysicalAddress` 131072를 돌려준다. 이 값은 페이지 번호이고(512 MiB), 게스트 RAM 바로 뒤다.
2. `SEC_COMMIT` 1 GiB 섹션은 만들 때 시스템 커밋이 약 +1000 MiB 는다.
3. `SEC_RESERVE` 1 GiB 섹션은 만들 때 약 +20-40 MiB로 잡음 안이다. HCS가 받고 VM이 시작한다. VM 작업자가 매핑해도 커밋은 늘지 않는다.
4. 그 섹션의 뷰에서 `VirtualAlloc(view, 256 MiB, MEM_COMMIT)`은 약 +250 MiB를 더한다. `DiscardVirtualMemory`는 커밋을 줄이지 않는다. 섹션 뷰에 `VirtualFree(MEM_DECOMMIT)`는 ERROR_INVALID_PARAMETER로 실패한다. 커밋은 섹션이 닫힐 때만 돌아온다.
5. 재지 않은 것: 호스트가 커밋하지 않은 페이지에 게스트가 닿을 때 게스트가 무엇을 보는가.

결정. 문서와 주소 찾기는 모든 섹션을 `\BaseNamedObjects\` 이름으로 적는다(`hcs_section_name`). 그래픽 섹션 둘은 `SEC_RESERVE`로 만든다. 5가 미지수이므로 게스트는 커밋되지 않은 페이지에 닿을 수 없어야 한다. 서비스는 섹션을 만들 때 허가 표 전체와 데이터 영역의 확인 칸을 커밋한다. 렌더러는 허가의 열쇠를 표에 쓰기 전에 그 64 KiB 조각들을 자기 뷰에서 커밋한다. 커밋한 조각은 비트맵에 적어 한 번만 커밋한다. 커밋이 실패하면(커밋 한도) 그 할당은 까닭을 한 번 남기고 복사 경로로 간다. 놓인 조각은 지금처럼 0으로 채우고 버린다. 물리 페이지는 돌아오고 커밋은 남는다. 그래서 커밋은 VM이 멈출 때까지 허가가 쓴 최고 수위만큼이다. 섹션 뷰의 길이는 `VirtualQuery`의 첫 범위가 아니라 같은 할당의 범위를 모두 더해 얻는다. 예약만 한 섹션은 커밋한 앞부분에서 첫 범위가 끝나기 때문이다. 동영상 영역(기본 64 MiB)은 처음에 `SEC_COMMIT`로 두었다. SPEC PR-7이 그 섹션이 크기 전체를 커밋한다고 적고 있었기 때문이다. 소유자가 2026-11-15에 그 줄을 바꾸기로 정해 동영상 섹션도 `SEC_RESERVE`로 만든다. 서비스는 만들 때 영역 머리의 64 KiB만 커밋한다. 창 관리자와 게스트 커널이 그림보다 먼저 읽는 것은 머리뿐이다(커널은 머리가 있는 첫 페이지만 `memremap`으로 읽고, 코덱 HAL은 머리와 메시지가 가리킨 슬롯만 읽는다). 이전 부팅의 섹션은 커밋된 페이지만 0으로 채우고 버린다. 창 관리자는 슬롯에 처음 쓰기 전에 자기 뷰에서 그 64 KiB 조각들을 커밋하고, 커밋한 조각을 적어 두어 한 번만 커밋한다. 커밋이 실패하면 그 그림은 메시지에 실려 가고 까닭은 영역마다 한 번 남는다. 마지막 디코더가 닫히면 커밋된 조각만 버린다.

### 앱에서 쓰기 추적과 그래픽 공유 메모리가 꺼져 있던 까닭 (2026-11-15, NFR-2, PR-3, PR-7)

본 것. 소유자 PC(0.2.4-dev.23, 이미지 17.0.0-16373615-15-dev.23)에서 PR #792(쓰기 추적)와 PR #795(그래픽 공유 메모리)가 들어간 뒤에도 Dragon Ball Legends의 로딩이 멈추고 4K 동영상이 조금 느렸다. 게임(pid 6421, `untrusted_app_34`)의 `logcat`은 두 줄을 남겼다.

- `host-visible memory: every block of each mapped copy is hashed at each submit, since write protection is not available (/proc/self/pagemap could not be opened: Permission denied, errno 13 ...`. 같은 부팅의 `com.google.android.gms`(pid 1207)는 `the pages written are found with write protection (userfaultfd and PAGEMAP_SCAN)`이었다. pagemap에 대한 avc 거부는 없었다.
- `host-visible memory is copied through the stream: the guest has no /dev/dsa_graphics_memory`. 노드는 있었다(`crw-rw-rw- root root 10,259`). 서비스 로그는 `host-visible graphics memory goes through 256 MiB of shared memory, which HCS places at 0x84000 in the VM (its grants at 0x94000)`였다.

확인한 자료. `frameworks/base`의 `core/jni/com_android_internal_os_Zygote.cpp`(main), `system/sepolicy`의 `private/domain.te`와 `private/app.te`(main), 이 저장소의 `dsa_dirty_pages.h`, `dsa_graphics_memory_device.h`, `dsa/kernel/patches/dsa-shared-memory.patch`, 위 "측정"의 1(HCS의 `GuestPhysicalAddress`는 페이지 번호다).

찾은 원인 1: pagemap은 SELinux가 아니라 파일의 주인이 막았다.

1. zygote는 앱 uid로 바꾼 뒤 `PR_GET_DUMPABLE`이 2이면 `PR_SET_DUMPABLE, 0`으로 내린다. 다시 1로 올리는 것은 `DEBUG_ENABLE_PTRACE`(디버그 가능한 앱, 또는 디버그 빌드의 설정)와 `PROFILE_FROM_SHELL`(셸에서 프로파일할 수 있는 앱)뿐이다. DSA 이미지는 `ro.debuggable=0`이므로 대부분의 앱은 dumpable이 아니다. gms는 셸 프로파일을 허용하는 앱이라 dumpable이었다고 본다(추정, 확인하지 않았다). 안티치트가 스스로 내렸을 수도 있다.
2. 커널은 dumpable이 아닌 프로세스의 `/proc/<pid>` 파일 주인을 root로 둔다(`task_dump_owner`). `pagemap`의 모드는 0400, `clear_refs`는 0200이다. 그래서 앱 자신의 uid가 연 `open("/proc/self/pagemap")`는 주인과 모드 검사에서 `EACCES`가 되고, SELinux 훅까지 가지 않으므로 avc가 남지 않는다.
3. SELinux는 막지 않는다. `domain.te`에 `allow domain self:{ fifo_file file } rw_file_perms;`가 있고, PR #792가 `PAGEMAP_SCAN`(0x6610) ioctl을 더했다. `pagemap_open`의 `proc_mem_open(PTRACE_MODE_READ)`는 자기 mm이면 ptrace 검사를 건너뛴다. pagemap에 대한 `neverallow`는 고칠 것과 관계가 없다.
4. soft-dirty도 같은 `pagemap`과 `clear_refs`를 쓰므로 같이 막혔다. userfaultfd 동기 모드(폴트마다 처리 스레드가 깨어난다)는 pagemap 없이 되지만, 프레임마다 수만 페이지를 쓰는 게임에서는 폴트 비용이 해시만큼 든다.

고친 것 1. 드라이버(`LinuxDirtyKernel::openOwnProcFile`)는 자기 `/proc` 파일을 열다 `EACCES`를 받고 프로세스가 dumpable이 아니면, 그 한 번의 `open`만 `PR_SET_DUMPABLE, 1`로 열고 곧바로 0으로 되돌린다. 커널은 메모리에 닿을 권한을 열 때만 보므로, 연 파일은 되돌린 뒤에도 읽기와 `PAGEMAP_SCAN`에 쓰인다. 대가: 그 몇 마이크로초 동안 같은 uid의 프로세스가 그 앱의 `/proc` 파일을 열 수 있다. 같은 uid는 그 앱 자신이고, 앱끼리의 ptrace는 SELinux가 따로 막는다. 정책은 바꾸지 않았다.

찾은 원인 2: 커널이 그래픽 영역을 받지 않았다.

1. mesa 0015가 장치를 쓰기 전에 보는 것은 `open("/dev/dsa_graphics_memory", O_RDWR)`와 `DSA_GRAPHICS_MEMORY_INFO` ioctl 둘뿐이다. `vendor.dsa.graphics_memory` 속성은 읽지 않는다(셸의 `getprop` 거부는 셸에만 해당하고 앱과 관계없다). 그런데 열기가 어떤 까닭으로 실패해도 "the guest has no /dev/dsa_graphics_memory"라고 적었다.
2. 노드의 레이블은 `gpu_device`(`vendor_file_contexts`)이고, 플랫폼은 `allow { appdomain -isolated_app_all } gpu_device:chr_file rw_file_perms;`로 열기, ioctl, 매핑을 준다. surfaceflinger, 컴포저 HAL, system_server(`graphics-vsock.cil`)도 연다. isolated 앱(Chrome과 WebView의 렌더러 프로세스)은 GPU를 쓰지 않는다. GPU 프로세스는 앱 자신의 도메인이다.
3. 커널 드라이버의 `open`은 영역을 받기 전에는 `-ENODEV`를 돌려준다. 영역은 init이 매개변수에 `0x94000,<길이>,0x84000,268435456`을 쓸 때 받는다. HCS의 값은 페이지 번호이므로 드라이버는 먼저 바이트 주소로 보고, 안 되면 페이지 번호로 다시 본다. 그런데 그래픽 드라이버는 첫 시도가 `-ENODEV`(머리가 없다)일 때만 다시 보았다. 바이트 주소 0x84000은 게스트의 낮은 RAM 안이므로 첫 시도는 `region_intersects` 검사에서 `-EINVAL`로 끝났고, 다시 보지 않았다. 그래서 모든 열기가 `-ENODEV`였다. 동영상 드라이버는 어떤 실패에도 다시 보므로 이 문제가 없다(0x80000, 64 MiB, 그 뒤가 바로 그래픽 영역 0x84000이다).

고친 것 2. 그래픽 드라이버도 첫 시도가 어떻게 실패하든 페이지 번호로 다시 본다(`dsa-shared-memory.patch`). 게스트 드라이버는 열기 실패를 errno별로 적는다(`ENOENT`, `ENODEV`, `EACCES`). `check-image.py`는 정책의 `PAGEMAP_SCAN` 허용, 매개변수의 레이블, 노드의 `gpu_device` 레이블, 속성 문맥, 그리고 Vulkan 드라이버에 두 고침의 문구가 들어 있는지 보고, 없으면 이미지를 거절한다.

동영상 경로. 코덱 HAL은 `/dev/dsa_video_pictures`를 연다(`picture_region.cpp`). `/dev/dsa_shared_memory`라는 노드는 없고, 그 이름은 커널 드라이버 파일의 이름이다. 정책은 `mediacodec`(dsa-codec2의 도메인)에 열기, 읽기, 매핑, 크기 ioctl(0x4450)만 준다. 이번 로그만으로는 동영상 경로가 켜졌는지 알 수 없다. 확인은 `logcat`의 `pictures come through 64 MiB of memory shared with the host`와 `dsa-wm.log`의 `video:` 줄의 "N in shared memory"다.

확인하지 못한 것: 커널과 mesa의 빌드(CI만), gms가 dumpable이었던 정확한 까닭, 고친 뒤 게임의 `UnityGfxDeviceWorker` CPU와 4K 동영상의 fps(소유자 PC).

## R43. 직접 매핑 모드에서 vmmem의 메모리가 오히려 700-850 MiB 는 까닭과 고친 것 (NFR-1, NFR-2)

**질문.** 소유자 PC(0.2.4-dev.15, Windows 11)에서 R39의 직접 매핑 모드(시스템 디스크와 추가 기능 디스크를 Hyper-V `VirtualPMem`으로 붙이고 erofs를 `dax=always`로 마운트)를 켜자 게스트 페이지 캐시(유휴 153 -> 93 MiB)와 VM private(90-250 MiB)는 줄었는데, vmmem의 작업 집합(`dsa memory`의 "resident")은 700-850 MiB 늘었다(유휴 5분 568 -> 1303 MiB, Play를 띄운 1분 867 -> 1719 MiB). Hyper-V는 영구 메모리의 파일을 어떻게 매핑하는가, 그 페이지는 무엇으로 세는가, 누가 돌려줄 수 있는가.

**방법.** 빌드하거나 시험하지 않았다. 바탕 화면과 창은 건드리지 않았다. 관리자 PowerShell에서 실행 중인 소유자의 VM(직접 매핑 모드로 부팅, 콘솔 로그에 `nd_pmem namespace0.0: region0 read-only`, `erofs (device pmem1p1)`)을 읽었다: `Get-Counter`의 `\Process(vmmemDSA)\Working Set`, `Working Set - Private`, `Private Bytes`, 그리고 `.scratch/dax-ws/`의 탐침(C# `Add-Type`)으로 `VirtualQueryEx`, `GetMappedFileNameW`, `QueryWorkingSetEx`(4 KiB마다 상주와 공유 비트). 돌려줄 수 있는지는 같은 탐침으로 `VirtualUnlockEx`를 시스템 디스크 보기 하나에만 불러 시험했다(아래 3). 읽은 문서는 HCS 스키마 참조(`VirtualMachine_Memory`, `VirtualPMemController`, `VirtualPMemDevice`, `VirtualSmbShareOptions`, learn.microsoft.com/virtualization/api/hcs/schemareference, 2026-11-14), `VirtualUnlock` 참조(learn.microsoft.com/windows/win32/api/memoryapi/nf-memoryapi-virtualunlock), Windows SDK의 `memoryapi.h`가 선언하는 `VirtualUnlockEx`(`api-ms-win-core-memory-l1-1-5`, windows-sys 0.61의 선언; Learn에 따로 쪽이 없다), 작업 관리자의 메모리 열 설명(scorpiosoftware.net/2023/04/12/memory-information-in-task-manager/).

**찾은 것.**

1. 매핑하는 방식. vmmemDSA의 주소 공간에 `MEM_MAPPED` 영역이 둘 있다: `\Device\HarddiskVolume3\ProgramData\DSA\direct-mapped\17.0.0-16373615-15-dev.14.vhd`의 보기 2212 MiB와 사용자의 `addons.vhd` 보기 346 MiB, 둘 다 `PAGE_READONLY`. 게스트 RAM은 `MEM_PRIVATE` 영역이다(`AllowOvercommit`, 지연 커밋). 곧 `Backing: "Virtual"`인 vPMEM은 VHD 파일의 읽기 전용 보기를 VM의 메모리 프로세스에 두고, 게스트가 읽은 페이지는 Windows 파일 캐시의 페이지가 그 프로세스의 작업 집합에 공유 페이지로 들어온 것이다. 잰 때 시스템 디스크 보기의 상주 478-487 MiB가 모두 공유(`QueryWorkingSetEx`의 shared 비트)였고, 작업 집합 1484 MiB, private 작업 집합 967 MiB, 그 차이 517 MiB가 보기 둘의 상주와 맞았다. WSL의 vmmemWSL은 작업 집합과 private 작업 집합이 같았다(파일 보기가 없다).
2. 왜 남는가. 이 페이지를 작업 집합에서 빼는 것은 Windows의 작업 집합 다듬기뿐이고, 그것은 메모리가 모자랄 때만 돈다. 게스트는 돌려줄 수 없다: 게스트의 회수, `drop_caches`, 빈 페이지 보고(R40)는 게스트 RAM(버디 할당자의 페이지)만 다루고, DAX 매핑을 풀어도 호스트의 보기는 그대로다. 그래서 부팅과 앱 시작이 한 번 읽은 이미지 페이지(프레임워크, 앱, 라이브러리, APEX)가 VM이 끝날 때까지 vmmem에 남았다. 직접 매핑하지 않을 때는 같은 바이트가 게스트 페이지 캐시에 들어오고, 게스트가 유휴 회수로 그것을 버린 뒤 빈 페이지 보고로 호스트에 돌려준다. 그 차이가 700-850 MiB다.
3. 호스트가 돌려줄 수 있다. 관리자(서비스는 SYSTEM)는 vmmem을 `PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_VM_OPERATION`으로 연다(PPL이 아니다). `VirtualUnlockEx`를 잠기지 않은 범위에 부르면 `VirtualUnlock`의 문서대로 그 페이지를 작업 집합에서 빼고 `ERROR_NOT_LOCKED`(158)로 답한다. 시스템 디스크 보기 전체에 한 번 부르자 그 보기의 상주가 478 MiB에서 1 MiB로, vmmem 작업 집합이 1336 MiB에서 863 MiB로 줄었고 private 작업 집합(853 -> 857 MiB)은 그대로였다. VM은 계속 돌았다(같은 PID, 서비스 로그의 메모리 줄과 게스트 보고가 이어졌다). 뺀 페이지는 깨끗한 파일 페이지라 쓰지 않고 대기 목록으로 가고, 게스트가 다시 만지면 디스크를 읽지 않고 대기 목록에서 돌아온다(소프트 폴트). 1-2분 뒤 다시 들어온 것은 17 MiB, 약 45분 유휴 뒤에는 212 MiB였다(그사이 쓰임은 모른다).
4. `EmptyWorkingSet`이나 `SetProcessWorkingSetSize(-1, -1)`은 쓰면 안 된다: vmmem의 private 페이지, 곧 게스트 RAM까지 빼서 페이지 파일로 쓰게 한다. 보기의 범위만 빼는 `VirtualUnlockEx`라야 한다.
5. HCS 설정으로는 막을 수 없다. `VirtualPMemController`는 `Devices`, `MaximumCount`, `MaximumSizeBytes`, `Backing`(`Virtual`, `Physical`)뿐이고, `VirtualPMemDevice`는 `HostPath`, `ReadOnly`, `ImageFormat`, `SizeBytes`, `Mappings`뿐이다. 작업 집합이나 다듬기에 관한 칸이 없다. `Physical`은 이름으로 보아 파일을 VM 메모리로 채우는 것이라 private 메모리가 되어 더 나쁘다(시험하지 않았다). 메모리 쪽 `EnableHotHint`, `EnableColdHint`, `EnableColdDiscardHint`, `EnableDeferredCommit`은 게스트 RAM의 힌트다. `DirectMapFaultClusterSizeShift`("direct mapped memory"의 폴트 클러스터)는 이미 RAM과 같은 64 KiB(shift 4)로 준다(`fine_grained_memory`, 콘솔 명령줄의 `page_reporting.fault_cluster_order=4`). 4 KiB로 줄이면 게스트가 한 페이지를 읽을 때 들어오는 양이 16분의 1이 되지만, 남는 문제는 그대로다(남는 것은 클러스터 탓이 아니라 아무도 빼지 않는 탓이다).
6. VSMB의 직접 매핑(`VirtualSmb.DirectFileMappingInMB`, `NoDirectmap`)은 Windows 게스트의 SMB 클라이언트가 쓰는 길이라 리눅스 게스트에는 클라이언트가 없다. WSL2는 vPMEM을 쓰지 않는다. hcsshim의 LCOW는 vPMEM을 쓰지만 DAX 없이 블록 장치로 쓴다(R39). 그래서 파일 캐시 쪽 의미를 주는 다른 공유로 바꾸는 길은 없었다.
7. 작업 관리자. 프로세스 탭과 세부 정보 탭의 기본 "메모리" 열은 private 작업 집합(세부 정보는 "메모리(활성 private 작업 집합)")이다. 그러므로 작업 관리자의 vmmemDSA 메모리 열에는 이 공유 페이지가 처음부터 들어가지 않는다(잰 때 967 MiB, 작업 집합은 1484 MiB). 늘어 보인 것은 `dsa memory`의 "resident"(작업 집합)와 성능 탭의 "사용 중"이다. 성능 탭의 "사용 중"은 작업 집합에 든 공유 페이지를 세고, 대기 목록으로 내려간 페이지는 "사용 가능"과 "캐시됨"에 든다. PC에서 세부 정보 탭에 "작업 집합(메모리)"와 "메모리(private 작업 집합)" 열을 더해 함께 보아야 한다(확인하지 못했다, 바탕 화면을 건드리지 않았다).

**바꾼 것.**

1. 서비스(Windows): 직접 매핑 모드일 때 스레드 `dsa-mapped-pages`가 10초마다 각 사용자 VM의 vmmem에서 공유 작업 집합(작업 집합 - private 작업 집합, `PROCESS_MEMORY_COUNTERS_EX2`)을 읽고, 32 MiB 이상이고 지난번부터 60초가 지났으면 `VirtualUnlockEx`로 `direct-mapped` 폴더의 파일과 그 사용자의 `addons.vhd`의 보기만 작업 집합에서 뺀다(`dsa_host_windows::mapped_pages`, 정책은 `dsa_host_core::direct_mapped::MappedPagesTrim`). 보기 파일 이름은 `GetMappedFileNameW`의 장치 경로를 `QueryDosDeviceW`로 바꾼 경로와 견주고, 폴더는 구분자에서만 맞춘다. 로그는 부팅의 첫 번째, 그다음 5분마다 한 줄: "direct-mapped: gave back N MiB of the mapped disks' pages from the VM's working set in K passes (they stay in the host's file cache); it holds M MiB of them now". 실패하면 부팅마다 한 번 이유를 적고 60초 뒤 다시 한다. 읽기 전용, 해시 확인, 매핑하는 파티션만 dm-verity 없음은 그대로다(디스크와 HCS 문서를 바꾸지 않았다).
2. 보고: `HostProcessMemory.mapped_kb`(로컬 API 5번)를 더했다. Windows는 VM의 공유 작업 집합, Linux는 `--pmem`으로 띄운 crosvm의 `RssFile`, macOS는 0. 서비스 로그의 메모리 줄은 그 값이 있을 때 "; N MiB of the vm's are pages of the disk files it maps, which the host drops without writing: M MiB without them"을 더하고, `dsa memory`는 "M MiB without the N MiB of the disk files the VM maps (...)"와 VM 줄의 ", N MiB of it mapped from the disk files"를, `--json`은 `mapped_kb`, `host_mapped_kb`, `host_own_kb`를 더한다. "the VM holds N MiB beyond what Android uses"는 매핑된 페이지를 빼고 센다. Windows와 Linux 설정 앱의 메모리 쪽은 VM 크기와 호스트 합계를 매핑된 페이지 없이 보인다. CI 측정(`measure.ps1`)은 `vm_mapped_disk_pages_mib`를 더한다.
3. 시험: `nfr1_the_mapped_disks_pages_are_given_back_once_there_are_enough`, `nfr1_the_mapped_disks_pages_are_given_back_at_most_once_a_minute`, `nfr1_the_log_says_what_the_give_backs_did_without_a_line_for_each`(core), `nfr1_the_mapped_disks_views_are_named_as_windows_names_them`, `nfr1_only_the_views_of_the_mapped_disks_are_given_back`(vm_config), `nfr1_the_vms_mapped_disk_pages_are_its_shared_working_set`, `nfr1_the_mapped_disk_pages_never_exceed_the_working_set`(host_memory), 그리고 보고, 로컬 API, 설정 앱, 측정 스크립트의 `nfr1_`/`nfr2_` 시험.

**기대하는 것(재지 않았다).** 부팅 뒤 1분 안에 vmmem 작업 집합이 DAX를 끈 때보다 낮아지고(게스트 페이지 캐시와 VM private가 준 만큼), 매핑된 페이지는 유휴에서 32 MiB 안팎, 앱을 쓰는 동안 그 앱이 1분 동안 만지는 양에 머문다. 비용은 1분에 한 번 그 앱이 쓰는 이미지 페이지의 소프트 폴트(64 KiB 클러스터마다 VM 나가기 한 번)다.

**확인하지 못한 것(PC에서 잴 것).**

- 0.2.4-dev.15와 같은 이미지, 같은 순서(유휴 5분, Play를 띄운 1분, Play 최소화)로 DAX 끔과 켬을 다시 잰다. `dsa memory`의 Host 합계와 "without the N MiB" 줄, VM 줄의 resident, private, mapped, "beyond", 서비스 로그의 "direct-mapped: gave back" 줄.
- 작업 관리자 세부 정보 탭에서 vmmemDSA의 "작업 집합(메모리)", "메모리(private 작업 집합)", "커밋 크기" 열과 성능 탭의 사용 중, 사용 가능, 캐시됨. 위 7의 판단(기본 메모리 열에는 공유 페이지가 없다)이 맞는지.
- Play를 쓰는 동안 끊김이 늘지 않는지(1분마다의 소프트 폴트). 늘면 간격을 늘이거나 창이 보이는 동안 바닥을 높인다.
- 서비스(SYSTEM)가 `PROCESS_VM_OPERATION`을 얻는지. 관리자는 얻었다. 못 얻으면 로그에 한 번 이유가 남는다.
- Linux(crosvm)에서도 같은 일이 생기는지. 파일 페이지가 crosvm의 RSS에 남는 것은 같을 것이고, 지금은 보고만 나눠 보인다. 돌려주기(`process_madvise`의 `MADV_COLD`나 `MADV_PAGEOUT`)는 하지 않았다.

## R44. 이슈 #387의 경고들: SurfaceFlinger의 네이티브 펜스, 렌더러의 DeviceOpTracker, `dumpsys SurfaceFlinger` (FR-4, PR-3)

**본 것.** 2026-11-14, 소유자 PC(호스트 0.2.4-dev.15, 이미지 17.0.0-16373615-15-dev.14). 부팅 뒤 약 한 시간의 `logcat -b all`에 `SurfaceFlinger: failed to dup EGL native fence sync: 0x3000`이 3831줄 있다. 같은 종류의 다른 줄(`failed to create EGL native fence sync`, GLConsumer의 `error dup'ing native fence fd`)은 없다.

**까닭.** 0x3000은 `EGL_SUCCESS`다. 줄을 내는 곳은 AOSP `libs/renderengine/skia/SkiaGLRenderEngine.cpp`의 `flushGL()`로, `eglDupNativeFenceFDANDROID`가 오류 없이 `EGL_NO_NATIVE_FENCE_FD_ANDROID`(-1)를 돌려준 경우다. ANGLE은 그 fd를 게스트 Vulkan 드라이버의 `vkGetFenceFdKHR`(SYNC_FD)에서 받는다. mesa gfxstream `ResourceTracker::on_vkGetFenceFdKHR`는 virtio-gpu 네이티브 동기화가 있으면 호스트 펜스를, 없으면 goldfish sync 장치로 fd를 만든다. DSA 게스트에는 둘 다 없다(패치 0008이 `hasVirtioGpuNativeSync`를 끄고, `/dev/goldfish_sync`가 없다). 그래서 함수는 `*pFd`를 건드리지 않고 `VK_SUCCESS`를 돌려주고, fd는 -1이다. `vkGetSemaphoreFdKHR`도 같다(`semInfo.syncFd`가 비어 `dup(-1)`).

**해가 있는가.** 없다. `flushAndSubmit()`은 fd가 -1이면 `submit(GrSyncCpu::kYes)`로 GPU가 끝날 때까지 CPU에서 기다린 뒤 프레임을 넘긴다. 확장이 아예 없을 때와 같은 길이다. 손해는 로그(한 시간에 수천 줄)와, 확장을 믿고 -1을 오류로 보는 사용자(GLConsumer의 해제 펜스)다.

**결정.** ANGLE의 `supportsAndroidNativeFenceSync`를 `debug.angle.feature_overrides_disabled`로 끈다. 그러면 ANGLE이 `EGL_ANDROID_native_fence_sync`를 내놓지 않고, RenderEngine은 `flushGL()` 앞에서 조용히 빈 fd를 돌려주며, `waitFence()`는 들어온 fd를 CPU에서 기다린다. 앱의 획득 펜스는 이미 -1이라(QSRI가 호스트에서 기다린 뒤 펜스 없이 답한다) 바뀌는 것이 없다. 업스트림 ANGLE도 Lavapipe에서 같은 까닭으로 끈다(`vk_renderer.cpp`). 진짜 sync fd(호스트가 신호하는 sync_file)는 게스트 커널 장치와 프로토콜이 있어야 하는 별개의 일이다.

**확인하지 못한 것.** 다음 이미지에서 `logcat -d -b all | grep -c "failed to dup EGL native fence"`가 0인지, `dumpsys SurfaceFlinger`의 GLES 확장 줄에 `EGL_ANDROID_native_fence_sync`가 없는지, 앱을 열고 닫을 때 깜빡임이나 찢어짐이 늘지 않는지.

### 렌더러의 `DeviceOpTracker.cpp:126 ... Leaking object.`

소유자 PC의 `dsa-wm.log`(30만 줄, 0.1.9부터 0.2.4-dev.15까지)에서 버전별로 셌다. `had a waitable pending ... Leaking object.`는 0.1.9에서 10, 0.1.10에서 2, 0.2.0에서 2, 0.2.1에서 67, 0.2.2에서 33, 0.2.3에서 33줄이고, `leaking garbage objects on destruction`도 0.2.3까지 128줄이다. 0.2.4-dev.1부터 dev.15까지는 둘 다 0이고, 패치 0024가 바꾼 문구(`destroyed with the device`)도 0이다. 실제로 새던 것이 맞다. 게스트 장치의 펜스와 세마포어(작은 드라이버 객체)가 장치가 없어질 때까지, 기다리는 일이 끝나지 않은 채 남았다. 까닭은 게스트가 펜스를 폴링 전에 재설정해 일이 영원히 대기 중으로 보이는 것과, 제출되지 않은 펜스였다. 패치 0024(88ad97f8)가 `vkResetFences` 때 먼저 폴링하고, 장치를 없앨 때 유휴를 기다린 뒤 남은 것을 모두 없앤다. 그래서 새로 고칠 것은 없다.

### `dumpsys SurfaceFlinger`의 FAILED_TRANSACTION

shell(uid 2000)로는 dev.14에서 전체 덤프(약 42 KB)가 된다. 실패는 루트에서만 난다. 보고자의 진단 묶음(`diag.zip`, 0.2.3)의 logcat에 `avc: denied { use } for scontext=u:r:surfaceflinger:s0 tcontext=u:r:dsa_su_root:s0 tclass=fd permissive=0`이 있다. dumpsys는 자기가 만든 파이프의 쓰는 쪽을 서비스에 넘긴다. 승인된 루트 명령의 도메인 `dsa_su_root`는 자기 행동에만 permissive이고, SurfaceFlinger는 enforcing이라 binder 드라이버가 fd 전달을 거부했고, 호출은 FAILED_TRANSACTION으로 끝났다. 루트 셸에서 `dumpsys`나 `cmd`(콜백을 넘긴다)로 부르는 모든 서비스가 같다. `--list`는 shell에서 돌린 것이었다. `su.cil`에 AOSP가 userdebug의 `su`에 주는 규칙(`private/domain.te`: 모든 도메인의 `fd use`, `fifo_file { write getattr }`, init을 뺀 도메인의 `binder { call transfer }`)을 `dsa_su_root`에 준다. 다음 이미지에서 루트 셸로 `dumpsys SurfaceFlinger | head`와 `cmd package list packages | head`가 되는지, `dmesg`에 `tcontext=u:r:dsa_su_root` 거부가 없는지 볼 것.

## R45. Framework 빌드가 작업마다 두 시간 걸린 까닭: GitHub 캐시가 컴파일러 캐시를 밀어냈다 (NFR-5)

**본 것.** 2026-11-14, `gh run view`의 단계 시간과 로그. develop 실행 43570028580(네 작업)은 컴파일러 캐시를 하나도 찾지 못했다("Cache not found", 접두어 `framework-ccache-<android>-<arch>-`까지). ccache 적중은 3.8에서 4.0 %이고, 빌드 단계는 android17 x86_64가 136분, android17 arm64가 97분, android16 x86_64가 106분, android16 arm64가 92분이었다. 브랜치 실행 43409226279에서 캐시를 찾은 android17 두 작업은 잠금 해시가 바뀌었는데도(947422에서 f6274d로) 적중이 94.6 %(모두 direct 적중)였고 빌드 단계가 19분과 20분, 작업 전체가 33분과 35분이었다. 캐시를 찾지 못한 android16 두 작업은 91분과 127분이었다. 캐시 크기는 실행 끝에 1.8에서 1.9 GB / 2.0 GB였다. `out/`은 14 GB였다.

**까닭.** ccache 설정(`base_dir`, `hash_dir=false`, `compiler_check=string:<clang 버전>`, `sloppiness`)은 맞다: 잠금이 바뀌어도 바뀐 파일 말고는 모두 맞는다. 잃는 것은 캐시 자체다. 2026-11-14의 저장소 캐시는 40개, 9.05 GB이고, 그중 프레임워크 것이 아닌 것(Rust, 렌더러, 게스트 프로그램, 이미지 캐시 2 GB)이 약 7.3 GB이며 하루에도 여러 번 읽힌다. 프레임워크 캐시 넷(각 1.7에서 1.8 GB)은 프레임워크가 빌드될 때만 읽히므로, 10 GB를 넘으면 GitHub가 가장 오래 읽히지 않은 것부터 지울 때 늘 먼저 지워진다. 43570028580이 남긴 넷 중 몇 시간 뒤에는 android17 x86_64 하나만 남아 있었다. develop은 브랜치 실행이 남긴 캐시를 읽을 수 없으므로, 브랜치에서 데운 캐시도 develop에는 도움이 되지 않는다.

**결정.** 컴파일러 캐시를 Actions 캐시가 아니라 실행의 artifact(`framework-ccache-<android>-<arch>`, tar 파일 하나, 압축하지 않음)로 둔다(`.github/scripts/framework/ccache-artifact.sh`). artifact는 10 GB 캐시 한도에 들지 않고 보존 기간 동안 지워지지 않는다. 공개 저장소이므로 표준 러너와 그 저장 공간에 요금이 없다. 복원은 이 브랜치, 없으면 develop의 가장 최근 것이고, develop 실행은 저장한 뒤 그보다 오래된 develop의 것을 지운다. 크기 한도는 3 GB로 올린다(빌드 하나가 1.9 GB). 빌드는 `ccache --show-stats --verbose`로 밀어낸 수도 보인다. `out/`(14 GB)은 캐시하지 않는다: 크고, 캐시를 찾은 빌드에서 Soong 분석은 3분쯤이다. 행렬은 가장 새 Android, x86_64를 먼저 둔다. Development build는 네 작업을 기다리지 않고, develop의 가장 최근 Framework 실행 중 가장 새 Android x86_64 작업이 성공한 실행에서 그 artifact를 artifact API로 받는다(실행이 아직 도는 중에도). 배포는 지금처럼 네 작업이 모두 성공한 실행을 쓴다.

**확인하지 못한 것.** 바뀐 워크플로로 돈 실행이 아직 없다. 다음 실행 둘에서 볼 것: 첫 실행은 artifact가 없으므로 android17 x86_64는 Actions 캐시에 남아 있으면 거기서 복원하고 나머지 셋은 처음부터 빌드한다. 두 번째 실행부터 넷 모두 "restoring framework-ccache-..."가 나오고, 적중이 90 % 넘고, 빌드 단계가 20분 안팎이어야 한다. artifact 올리기와 받기가 각각 몇 분인지, "Cleanups"가 0인지도 본다.

## R46. 대화 상자가 입력 위치보다 58 px 아래에 그려지는 까닭: 캡션 바 인셋이 태스크의 모든 창에 닿는다 (FR-22, FR-3)

**기준.** 2026-11-15 소유자 PC(DSA 0.2.4-dev, Android dev.20, 200% 모니터, 게스트 262 dpi)에서 Play 스토어의 대화 상자(`TYPE_APPLICATION`, gravity CENTER, wrap_content, `surfaceInsets=Rect(53,53-53,53)`, 활동과 같은 프리폼 태스크)를 그려진 자리에서 누를 수 없었다. `dumpsys window`의 태스크 프레임은 `[2107,0][3152,1296]`, 대화 상자는 `parent=[2107,58][3152,1296]`, `frame=[2225,259][3034,1094]`이고 `dumpsys input`의 터치 영역도 그 프레임이다. 창의 화면 갈무리에서 대화 상자는 프레임보다 58 px(제목 표시줄 띠의 높이) 아래, 창 픽셀 y=317..1147에 있다. x는 맞다. `adb shell input tap`으로 그려진 단추 자리(게스트 (2519,1060))는 아무 일도 없고, 58 px 위(2519,1002)는 "나중에"를 누른다. 이 조사는 코드와 dex만 읽었다. 기기는 만지지 않았다. 프레임워크 소스는 `android16-release`의 `InsetsSource`, `InsetsPolicy`, `WindowState`, `DecorView`와 `.scratch/caption-research/a16`의 것을, `services.jar`는 `.scratch/caption-statusbar/a16`의 Android 16 jar(`classes3.dex`)를 make-image.py의 dex 읽기 함수로 읽었다.

### 본 것

- hwcomposer와 호스트는 층을 SurfaceFlinger가 준 자리에 그린다. `compose_request.cpp`는 층마다 `displayFrame`을 태스크의 왼쪽 위로 옮길 뿐이고(`relativeTo`), `task_composer.cpp`는 `displayFrame`과 `sourceCrop`을 그대로 넘기며, gfxstream의 `CompositorVk::buildCompositionVk`도 `displayFrame`을 목표 크기로 나눠 그대로 놓는다. 호스트는 태스크마다 합성된 프레임 하나를 받으므로 층마다 다르게 옮길 곳이 없다.
- 대화 상자의 표면은 SurfaceFlinger에서 프레임보다 53 px 큰 `[2172,206][3087,1147]`이다(표면 인셋). 갈무리에서 그려진 대화 상자의 아래 끝 1147은 이 표면의 아래 끝과 같고, 높이는 프레임(835 px)보다 5 px 짧은 830 px이다. 표면은 제자리에 있고, 앱이 표면 안에서 내용을 58 px 아래로 그려 넘친 5 px(58 - 53)가 잘린 것이다.
- 에이전트는 태스크에 `statusBars`와 `captionBar` 소스를 준다(`AndroidTaskActions.setCaptionInset`, 같은 프레임, 높이 58 px). 상태 표시줄 소스는 창 프레임과 겹치는 만큼만 인셋이 되므로 대화 상자에는 0이다.
- 캡션 바 소스는 겹침을 보지 않는다. `InsetsSource.calculateArbitraryInsets`는 type이 `captionBar()`이면 창이 어디에 있든 `Insets.of(0, frame.height(), 0, 0)`을 돌려준다(끌어 옮기는 동안 캡션의 위치가 창 프레임보다 늦게 바뀌는 문제를 피하려는 것, b/254128050). 그래서 태스크의 모든 창이 위쪽 58 px 캡션 바 인셋을 받는다.
- 이것을 창에서 떼어 놓는 것이 없다. 이미지의 Android 16 `InsetsPolicy.enforceInsetsPolicyForTarget`(dex)에는 전체 화면이 아닌 창에서 캡션 바 소스를 지우는 반복(`!attrs.isFullscreen() || attrs.getFitInsetsTypes() != 0`, 예전 소스에 있던 것)이 없다. 그 메서드가 부르는 것은 차례로 `removeSource`, `systemBars`, `getSourceProviders`, `overridesFrame`, `isFloating`, `captionBar`, `ime`, `InsetsState.set`뿐이다. 떠 있는 창 모드에서 남기는 유형은 원래 `captionBar()`와 IME이고, R30에서 `systemBars()`로 넓혔다. 넓히기 전에도 캡션 바 소스는 대화 상자에 닿았으므로, 이 문제는 R30이 아니라 캡션 바 소스를 준 때부터 있었다.
- `DecorView.onApplyWindowInsets`는 `FLAG_LAYOUT_IN_SCREEN`이 없고 높이가 `WRAP_CONTENT`인 창(대화 상자)에서 `getSystemWindowInsetTop()`(캡션 바 포함)을 `mFloatingInsets.top`으로 잡고 소비한다. `onMeasure`는 높이 한도에서 그만큼 빼고(`mApplyFloatingVerticalInsets`), `onLayout`은 루트 뷰를 `offsetTopAndBottom(mFloatingInsets.top)`으로 58 px 내린다. 그리기는 루트 RenderNode의 위치를 따르지만, 터치는 ViewRootImpl이 창 좌표 그대로 루트 뷰에 주므로 루트 자신의 위치만큼 옮겨지지 않는다. 그래서 그림은 58 px 아래, 단추의 터치 자리는 그대로다. 너비가 `WRAP_CONTENT`인 대화 상자는 `mFloatingInsets.left`에도 `getSystemWindowInsetTop()`이 들어가 오른쪽으로도 58 px 밀린다(AOSP의 코드 그대로). 위쪽 시스템 인셋이 프레임과 겹치지 않는 폰에서는 이 값이 0이라 드러나지 않는다.
- 닿는 창: 태스크 안의 PhoneWindow 창 중 `FLAG_LAYOUT_IN_SCREEN` 없는 wrap_content 창. `Dialog`, `AlertDialog`, 날짜와 시간 선택 대화 상자, 컨텍스트 메뉴(`MenuDialogHelper`가 AlertDialog로 띄운다)가 그렇다. 기본 창(MATCH_PARENT)은 원래 띠 아래에 놓이고 싶어 하므로 맞다. `PopupWindow`(드롭다운, 스피너, 팝업 메뉴)는 DecorView가 아니라 `PopupDecorView`를 쓰고 `FLAG_LAYOUT_IN_SCREEN`을 기본으로 켜므로 이 오프셋이 없다. 토스트와 IME 창은 태스크 밖에 있다. 제목 표시줄 띠가 없으면(전체 화면, 높이 0) 소스가 없으므로 문제도 없다. 배율과는 상관없이 늘 띠의 높이만큼 어긋난다.

### 고칠 수 있는 곳

hwcomposer와 호스트 합성기는 틀리지 않았으므로 거기서 옮기면 안 된다. 앱이 표면 안에서 내용을 옮긴 것이라, 합성기가 대화 상자 층을 58 px 올리면 `FLAG_LAYOUT_IN_SCREEN`을 켠 대화 상자나 PopupWindow처럼 바르게 그린 창이 거꾸로 어긋나고, 잘린 아래 5 px도 돌아오지 않는다. 고칠 곳은 캡션 바 소스가 어느 창에 닿느냐다.

1. 이미지의 창 관리자(`services.jar`): `enforceInsetsPolicyForTarget`에서 전체 화면이 아닌 창(`!attrs.isFullscreen()`)의 캡션 바 소스를 지운다. Android가 예전에 같은 까닭으로 두었던 규칙이다. 기본 창은 캡션 바 인셋(`statusBars()`, `systemBars()`, `captionBar()`)을 지금처럼 받고, 대화 상자에는 겹치지 않는 상태 표시줄 소스만 남아 위쪽 인셋이 0이 된다. SPEC의 약속은 그대로다. 비용: 지금의 dex 편집(`edit_dex`)은 같은 크기의 명령 안에서 바꾸기만 하므로 새 코드를 넣지 못한다. 넣으려면 셋 중 하나가 든다. 이미지 빌드에 smali/baksmali나 d8 같은 새 도구를 들이기(새 도구라 소유자 승인), `edit_dex`가 코드 항목을 옮기고 dex의 맵과 오프셋을 다시 쓰게 넓히기(크고, 실기 없이 맞추기 어렵다), Framework 빌드가 `services.jar`를 소스에서 패치해 빌드하기(지금은 네이티브 라이브러리만 빌드한다. 자바 프레임워크를 더하면 빌드가 크게 는다). 어느 것이든 Android 16과 17 모두 맞춰야 한다.
2. 에이전트만: 캡션 바 소스는 앱이 제목 표시줄을 직접 그리는 태스크에만 주고(그 앱은 캡션 바 인셋과 경계 사각형이 있어야 한다), 나머지 태스크에는 상태 표시줄 소스만 준다. 이미지는 바뀌지 않고 대부분의 앱에서 대화 상자가 바로잡힌다. 비용: 그 태스크의 앱은 `getInsets(captionBar())`로 0을 받는다(폰과 같다). SPEC FR-22가 위쪽 인셋을 `captionBar()`로도 준다고 약속하므로 그 약속을 바꾸는 일이고, 제목 표시줄을 직접 그리는 앱(Chrome의 탭 줄 같은)의 대화 상자는 여전히 어긋난다.

1이 약속을 지키며 모든 경우를 고친다. 무엇으로 할지는 소유자의 결정이다(새 도구 또는 프레임워크 소스 빌드, 아니면 SPEC 변경).

### 확인하지 못한 것

- Android 17의 `services.jar`와 `DecorView`. 소유자 PC의 이미지는 Android 17인데 dex는 Android 16 것만 읽었다. R30에서 두 버전의 `enforceInsetsPolicyForTarget` 소스가 같은 꼴임을 보았다.
- 기기에서 대화 상자의 `mFloatingInsets`나 루트 뷰의 위치를 직접 보지 않았다. `adb shell dumpsys activity top`으로 대화 상자 창의 `InsetsController` 상태에 `captionBar` 소스가 있는지, 뷰 계층에서 DecorView의 `top`이 58인지 보면 확인된다.

### 결정 (2026-11-15)

소유자가 1을 골랐고, 그 방법으로 Framework 빌드가 `services.jar`를 소스에서 패치해 빌드하는 것을 승인했다. SPEC FR-22의 약속은 그대로다.

- 패치: `dsa/guest/framework/patches/frameworks/base/android16`과 `android17`의 `0003-give-a-dialog-no-caption-inset.patch`. `enforceInsetsPolicyForTarget`은 부모만큼 크지 않은 창(`!attrs.isFullscreen()`: 대화 상자, 컨텍스트 메뉴)과 창 관리자가 띠 아래에 놓는 창(`getFitInsetsTypes()`에 `captionBar()`나 `statusBars()`가 있다)에서 캡션 바 소스를 지운다. 태스크의 전체 크기 edge-to-edge 창은 그대로 받는다. 상태 표시줄 소스는 지금처럼 남는다. 고정한 소스를 내려받아 보니 Android 16에는 같은 규칙이 `relativeInsets` 플래그가 꺼졌을 때만 도는 꼴로 남아 있었고(공개 빌드는 플래그를 켜므로 R8이 지웠다, 위의 dex 관찰과 맞는다), Android 17에는 없다. 그래서 플래그 없이 다시 넣었다. 조건에서 Android의 `getFitInsetsTypes() != 0`을 캡션 바와 상태 표시줄 비트로 좁혔다. 둘 다 아닌 유형만 맞추는 전체 크기 창은 띠에 겹치므로 캡션 바 인셋을 받아야 한다.
- `services.jar`의 dex 편집 셋도 소스 패치로 옮겼다. 떠 있는 창이 `systemBars()`를 받는 R30의 편집은 같은 0003에, `getNativelySupported64BitAbis`는 0004에, WebView zygote를 첫 렌더러와 함께 띄우는 편집은 0005(`ensureZygoteStarted`를 비운다)에 있다. 이미지가 빌드의 jar를 쓰면 dex 편집을 하지 않는다. check-image의 세 검사는 어느 jar에도 그대로 맞는다.
- 빌드: 자바 프레임워크는 플랫폼 대부분에 닿으므로 네이티브 파일을 만드는 줄인 트리로는 빌드하지 않는다. Framework build 워크플로에 `Build services.jar` 작업을 더했다. 고정한 매니페스트(SHA-256으로 확인)가 기본으로 동기화하는 모든 프로젝트를 그 커밋으로 받고(`framework_lock.py services-lock`, Clang과 Rust 프리빌트만 네이티브 잠금처럼 일부), 공개 빌드 자신의 제품(`aosp_cf_x86_64_only_phone`)과 릴리스 구성으로 `system/framework/services.jar`만 dexpreopt 없이 빌드한다(`.github/scripts/framework/build-services.sh`). dex는 아키텍처와 상관없으므로 x86_64 대상 하나로 두 이미지에 쓴다. 네이티브 빌드는 자바 소스만 바꾸는 패치를 적용하지 않는다(`apply-patches.py --native`).
- 이미지: 네이티브 빌드(`Build the native framework`)는 services 빌드를 기다리지 않고 함께 시작해 자기 파일을 중간 아티팩트 `framework-native-<android>-<arch>-<version>`으로 남긴다. 둘이 끝나면 판과 아키텍처마다 `Pack the framework files` 작업이 그 파일에 `services.jar`를 더해(`collect.py --add-services`, `--services`로 한 번에 모은 것과 같은 폴더) 이미지 배포가 받는 `framework-<android>-<arch>-<version>`을 남긴다. 그 아티팩트는 이 작업만 남기므로 services 빌드가 끝나기 전에는 생기지 않는다. make-image.py `--framework`는 그 jar를 공개 빌드의 것 대신 넣는다. dexpreopt 없는 빌드는 dex를 압축하므로 공개 빌드처럼 dex를 압축 없이 정렬해 저장하고(`image_services_jar`), 편집한 jar처럼 게스트의 부트 이미지에 맞춰 다시 컴파일한다. image.json의 `framework`가 이미지에 들어간 jar의 SHA-256을 적고, check-image가 같은 jar인지 본다. services 작업이 실패하면 아티팩트에 jar가 없고, 이미지는 예전처럼 공개 빌드의 jar를 dex 편집한다(그 이미지의 대화 상자는 여전히 어긋난다).

확인하지 못한 것: 이 변경은 CI에서 돌지 않았다. 전체 트리를 받는 크기(수십 GB)와 표준 러너(16 GiB 메모리, 스왑 12+24 GiB)에서 Soong 분석과 자바 빌드가 시간 안에 끝나는지, 패치가 고정한 소스에 그대로 적용되는지(`check-patches.sh`)는 Framework build를 손으로 돌려 봐야 안다. 기기에서 대화 상자가 그려진 자리에서 눌리는지도 그 뒤에 본다.

첫 실행(2026-11-14, 실행 43637660922)에서 android17의 services 작업이 `Build services.jar` 단계 약 50분째에 "The hosted runner lost communication with the server"로 끝났다. 로그가 남지 않아 분석 중이었는지 자바 빌드 중이었는지는 모른다. 빌드가 프로세서 4개를 모두 쓰고 스왑하는 동안 러너 에이전트가 응답하지 못한 것으로 보고 다음을 더했다. ninja 작업 2개(`DSA_SERVICES_JOBS`), 높은 메모리 작업 1개(`NINJA_HIGHMEM_NUM_JOBS=1`), Soong 분석의 `GOMEMLIMIT=10GiB`, 가장 낮은 프로세서와 디스크 우선순위, 빌드의 OOM 점수 1000과 러너 프로세스의 -1000, zswap(메모리의 20 %), `vm.watermark_scale_factor=200`, `--skip-soong-tests`. 스왑은 키우지 않았다. 두 스왑 파일을 둔 채 받기 뒤 디스크에 17 GB만 남는다(실행 43633250360). 이 설정으로 시간 안에 끝나는지는 다음 Framework build가 보인다.

### android17의 분석이 표준 러너에서 끝나지 않은 원인 (2026-11-15)

위 설정으로 돌린 실행 43644988414에서도 android17은 끝나지 않았다. 같은 실행의 두 작업 로그(android17 작업 132600961496, android16 작업 132600961513)와 고정한 `build/soong`(android17 `6722dd88`, android16 `f389fa2a`), `build/blueprint`(`7f2058de`, `c39c8a4c`) 소스를 읽었다. 이 PC에서는 아무것도 빌드하지 않았다.

| | android16 (통과) | android17 (실패) |
|---|---|---|
| 프로젝트 수, 트리 크기 | 1002개, 73 GB | 1075개, 82 GB |
| 받기 뒤 남은 디스크 | 26 GB | 17 GB |
| `soong_build` 빌드 | 약 1분 | 약 1분 |
| Android.bp 분석 | 9분(22:07:55에서 22:16:43) | 22:11:00부터 58분 동안 출력 없음. 23:09:00에 "The runner has received a shutdown signal", `soong bootstrap failed with: signal: killed` |
| 분석이 쓴 디스크 | 8 GB(26에서 18 GB) | 알 수 없음 |
| 분석 뒤 스왑 | 263 MiB | 알 수 없음 |
| 배너 | `SOONG_ONLY=true` | `SOONG_ONLY=true`, `SOONG_INCREMENTAL_ANALYSIS=true` |
| 전체 | 64분에 `services.jar` 22.8 MB | 없음 |

찾은 것은 둘이다.

1. **Android 17은 Soong의 증분 분석을 기본으로 켠다.** `ui/build/dumpvars.go`가 릴리스 플래그 `RELEASE_SOONG_INCREMENTAL_ANALYSIS`가 `true`이고 환경 변수 `SOONG_INCREMENTAL_ANALYSIS`가 없으면 `incrementalBuildActions`를 켠다. 로그의 배너가 `SOONG_INCREMENTAL_ANALYSIS=true`이고, 죽을 때 찍힌 `soong_build` 명령에 `--incremental-build-actions`가 있다. Android 16의 Soong에는 그 플래그를 읽는 코드가 없고 명령줄 옵션으로만 켜진다. 켜지면 분석은 ninja 파일을 쓰는 것에 더해 모듈마다 입력 해시를 계산하고, 프로바이더를 모두 직렬화해 `out/soong` 아래의 키-값 저장소(pogreb: `providers.db`, `module_actions.db`, `singleton_actions.db`, `references.db`)에 쓰고, 모듈의 ninja 문장을 한 벌 더 `ninja.db`에 쓴다(`blueprint/incremental.go`, `context.go`의 `writeIncrementalModules`와 `cacheModuleBuildActions`). 같은 트리를 다시 분석할 때 바뀌지 않은 모듈을 건너뛰려는 것인데, 이 작업은 새 트리를 한 번 분석하고 버린다. 그러니 얻는 것 없이 메모리와 디스크만 든다. 디스크만 보아도 Android 16의 분석이 8 GB를 썼는데 Android 17은 ninja 문장을 두 벌 쓰고 남은 디스크가 17 GB였다.
2. **`GOMEMLIMIT`은 분석에 닿은 적이 없다.** soong_ui는 `soong_build`를 ninja 규칙 `env -i $env "$BUILDER" ...`로 띄운다(`blueprint/bootstrap/bootstrap.go`). `$env`에는 `soong.go`의 `invocationEnv`에 든 것만 들어가고, 디버거를 붙일 때의 `GODEBUG`뿐이다. 실패한 로그의 명령도 `env -i  "$BUILDER"`로 사이가 비어 있다. 그래서 두 버전 모두 `soong_build`는 Go 기본값(GOGC 100)으로 돌았고, 힙은 살아 있는 양의 두 배까지 자란 뒤에야 수거되었다. 위의 첫 대응에서 넣은 `GOMEMLIMIT=10GiB`는 soong_ui에서 멈췄다.

58분 동안 메모리와 디스크 수치가 하나도 찍히지 않았으므로, 러너를 잃은 직접 원인이 스왑 폭주인지 디스크인지는 로그로 가를 수 없다. 다만 두 버전의 분석에서 확인되는 차이는 프로젝트 7 % 증가와 증분 분석 하나이고, 7 %로는 9분이 58분 이상이 되지 않는다.

바꾼 것(`.github/scripts/framework/build-services.sh`, `dsa/guest/framework/framework_lock.py`):

- `SOONG_INCREMENTAL_ANALYSIS=false`를 내보낸다. `ui/build/config.go`가 이 값을 읽어 릴리스 플래그보다 앞세운다. Android 16의 Soong은 이 변수를 읽지 않으므로 Android 16의 빌드는 그대로다. 증분 분석을 끈 경로는 Kati를 쓰는 빌드가 늘 타는 경로다(`soong_build`는 증분 분석을 soong-only일 때만 켠다).
- `framework_lock.py soong-memory-limit`이 트리의 `build/soong/ui/build/soong.go`에서 `invocationEnv`를 만드는 줄 아래에 `GOMEMLIMIT`을 넘기는 세 줄을 넣는다. soong_ui는 빌드를 시작할 때 이 소스에서 빌드되므로 첫 실행부터 적용된다. 그 줄은 두 버전에서 같고, 줄이 없거나 둘이면 빌드를 멈춘다. 변수는 하나만 넘긴다. 규칙이 맵을 Go의 맵 순서로 쓰므로, 둘이면 분석과 빌드 사이에 명령이 달라져 ninja가 트리를 다시 분석할 수 있다. 한도를 넘게 살아 있으면 Go는 시간의 절반까지만 수거에 쓰고 힙이 한도를 넘게 두므로, 한도는 분석을 늦출 뿐 멈추지 않는다.
- 빌드 내내 1분마다 한 줄(`[room ...]`)을 찍는다: 쓸 수 있는 메모리, 스왑 사용량과 zswap이 쥔 양, 쓰기를 기다리는 페이지, 메모리와 디스크 압력(PSI 10초 평균), 남은 디스크, 부하, 가장 큰 프로세스 셋의 RSS와 스왑. 빌드의 낮은 우선순위 밖에서 돈다.
- 분석만 `DSA_ANALYSIS_MINUTES`(45분)로 묶었다. Android 16은 9분이 걸리고, 러너를 잃은 두 실행은 50분과 58분째였다. 넘으면 스크립트가 러너가 응답하는 동안 스스로 멈추고 무엇이 모자랐는지 말한다.
- 분석이 끝나면 `out/soong/bootstrap.ninja`에서 `soong_build`가 `GOMEMLIMIT`과 함께, `--incremental-build-actions` 없이 떴는지 보고, 아니면 경고한다.
- Android 17의 musl 호스트용 Rust 툴체인(`prebuilts/rust-toolchain/linux-musl-x86`, 세 버전 6.0 GB)을 glibc용과 같은 꼴로 빌드의 버전 하나만 받는다(`SERVICES_TREE_CONES_LIKE`). 루트의 `Android.bp`는 남으므로 분석이 읽는 빌드 파일은 그대로이고, 디스크가 약 4 GB 더 남는다. Android 16의 매니페스트에는 이 프로젝트가 없어 그 트리는 통과한 실행과 같다.

맞을 것으로 보는 근거: Android 16의 분석은 한도 없이도 9분에 끝났고 끝난 뒤 스왑이 263 MiB였으니, 힙이 두 배까지 자라고도 15.6 GiB 안에 있었다. 증분 분석을 끈 Android 17의 분석은 같은 경로에 프로젝트만 7 % 많고, 이제 힙이 10 GiB에서 수거된다. 디스크는 17 GB에 4 GB가 더해지고 ninja 문장을 한 벌만 쓴다.

하지 않은 것과 이유:

- `cts`(2.7 GB)와 다른 테스트 트리를 빼는 것. 분석할 모듈이 줄지만 얼마나 줄어 메모리가 얼마나 남는지 잰 값이 없고, 빠진 모듈이 분석을 오류로 멈추는지 CI 밖에서 확인할 길이 없으며, 통과하는 Android 16의 트리도 바뀐다. `[room]` 줄이 분석의 최고 메모리를 보여 주면 그 수치로 정한다.
- `SOONG_PARTIAL_ANALYSIS=<모듈>`(Android 17에만 있다. 이름을 준 모듈 밖의 모듈 그룹을 `passive`로 둔다). 필요한 것만 분석하는 바로 그 기능이지만 이 리비전에서 `nothing` 목표와 설치 경로 조회가 그대로 되는지 읽기만으로는 알 수 없다. 위의 것으로 모자랄 때 다음으로 시험할 것이다.
- Soong 없이 javac와 d8로 직접 빌드하는 길. 위의 원인이 맞으면 필요하지 않다.

확인하지 못한 것: 이 변경은 CI에서 돌지 않았다. Android 17의 분석이 실제로 45분 안에 끝나는지, 증분 분석을 끈 뒤의 최고 메모리와 ninja 파일 크기, musl 툴체인을 한 버전만 둔 트리를 Soong이 그대로 분석하는지, 분석 뒤 자바 빌드가 Android 17에서 남은 디스크로 끝나는지는 다음 Framework build의 `[room]` 줄과 결과가 보인다.

## R47. Vulkan 드라이버가 없는 GPU에서 호스트 Vulkan으로 Dozen(Vulkan on D3D12)을 쓰는 길 (PR-3, NFR-7, FR-27)

**질문.** 이슈 #610(Intel Iris Pro 5200, Haswell, MacBook Pro 2015의 Boot Camp)처럼 Windows Vulkan 드라이버가 없는 GPU에서는 호스트 렌더러(gfxstream)가 시작하지 못한다. 소유자는 두 번째 안드로이드 그래픽 경로를 거절했고 CPU ASTC 디코딩도 원하지 않는다. Mesa의 Dozen(`dzn`, Vulkan을 D3D12 위에 구현한 드라이버)을 호스트 Vulkan 구현으로만 바꿔 끼우면 경로는 하나로 남는다. 이것이 서는가, 어떤 GPU를 살리는가, 어떻게 싣는가.

**기준.** 소스와 문서만 읽었다. 이 PC에서 Mesa나 gfxstream을 빌드하지 않았고, 렌더러를 띄우지 않았고, 바탕 화면은 건드리지 않았다.

| 자료 | 판 |
|---|---|
| Mesa `src/microsoft/vulkan/`(`dzn_device.c`, `dzn_util.c`, `dzn_dxcore.cpp`, `meson.build`) | `.scratch/mesa-full`, `VERSION` 25.0.0-devel |
| Mesa Matrix(mesamatrix.net), Mesa 26.0.0 릴리스 노트, Arch `vulkan-dzn` 26.2.3 | 2026-11-15에 읽음 |
| gfxstream 호스트 `host/vulkan/VkCommonOperations.cpp`, `VkDecoderGlobalState.cpp` | `d047a572`(`dsa/graphics/fetch.sh`의 고정 리비전) |
| DSA `dsa/graphics/host/dsa_gfx_display.cpp`, `dsa_gfx_backend.h`, 패치 0007, 0012, 0013, 0019 | `origin/develop` `0e3856b5` |
| Vulkan-Loader `loader/loader_windows.c` | KhronosGroup `main`, 2026-11-15 |
| Intel 지원 문서 000057520(Haswell의 DirectX 12 제거), Broadwell 드라이버 15.40 릴리스 노트 | intel.com, 2026-11-15 |
| OpenCL, OpenGL, and Vulkan Compatibility Pack(Store 9NQPSL29BFFF, winget `Microsoft.OpenCLGLVulkanCompatibilityPack` 1.2404.1.0) | 2026-11-15 |
| DirectXShaderCompiler 1.8.2505 릴리스, NuGet `Microsoft.Direct3D.DXC`, `Microsoft.Direct3D.WARP`의 라이선스 표기 | 2026-11-15 |
| 이 PC의 `C:\Windows\System32`(파일 목록만) | Windows 11 Pro 26300 |

### 결론

Dozen은 "D3D12 드라이버가 있고 Shader Model 6을 받는 GPU인데 Windows Vulkan 드라이버가 없는" 기기에서 gfxstream을 돌릴 수 있는 유일한 열린 길이다. gfxstream과 DSA 렌더러가 Windows에서 반드시 쓰는 것(Win32 외부 메모리, D3D11 공유 텍스처 가져오기, Win32 세마포어, 스왑체인 확장, 장치 LUID)은 Dozen에 모두 있다. 그러나 두 가지를 먼저 알린다.

1. **이슈 #610의 Iris Pro 5200은 Dozen으로도 GPU에서 돌지 않는다.** Intel은 드라이버 15.40.44.5107부터 Haswell(4세대 Core)의 DirectX 12를 보안 문제로 껐다. 그 GPU에는 D3D12 하드웨어 장치가 없으므로 Dozen이 올라설 곳이 없다. 남는 것은 Windows의 소프트웨어 D3D12(WARP) 위의 Dozen, 곧 CPU 렌더링이다. 앱은 그려지지만 3D 게임은 느리고, ASTC 에뮬레이션도 CPU에서 돈다.
2. **Dozen은 `dxil.dll`이 있어야 시작한다.** `dzn_CreateInstance`는 DXIL 검증기(`dxil_create_validator`)를 열지 못하면 `VK_ERROR_INITIALIZATION_FAILED`로 끝난다. `dxil.dll`은 Microsoft의 소스가 일부 닫힌 재배포 바이너리(`LICENSE-MS.txt`)라, DSA가 직접 실으면 NFR-7("모든 구성 요소는 소스가 공개")에 걸린다. 이 PC의 `System32`에는 `dxil.dll`이 없다(Edge WebView의 사본만 있다). 소유자의 결정이 필요하다(아래 "제안").

### 1. Dozen의 현재 상태

- 판과 적합성. 읽은 소스는 `DZN_API_VERSION`이 `VK_MAKE_VERSION(1, 2, ...)`, `conformanceVersion`이 0.0.0.0이고, 장치를 만들 때마다 `vk_warn_non_conformant_implementation("dzn")`을 부른다. Khronos 적합 제품 목록에서 Dozen을 찾지 못했다. 공개된 CTS 기록은 2023년의 Vulkan 1.0 통과율 99.75%(Phoronix, WARP에서 돈 Mesa CI)이고, Vulkan 1.2의 통과율(약 99.86%)은 검색 요약으로만 보았다. Mesa Matrix(2026-11)는 확장 66개(21.2%)를 적고, 2026-11-09에 `VK_EXT_depth_clip_control`이 들어갔다. 개발은 느리지만 이어지고, 26.x에도 포함된다.
- gfxstream 호스트(`VkCommonOperations.cpp`)가 쓰는 것과 Dozen(25.0-devel 소스)의 대조:

| gfxstream이 쓰는 것 | 쓰는 곳 | Dozen |
|---|---|---|
| Vulkan 1.1 인스턴스, `VK_KHR_get_physical_device_properties2` | 장치 탐색 | 있다(1.2) |
| `VK_KHR_external_memory`, `_win32`, `dedicated_allocation`, `get_memory_requirements2` | ColorBuffer 내보내기와 가져오기, 없으면 외부 메모리를 끈다 | 있다. 내보내기는 `D3D12_HEAP_FLAG_SHARED` |
| `VK_KHR_external_semaphore_win32` | 게스트에 항상 켜는 확장 | 있다 |
| `VK_KHR_external_fence_*` | 게스트 쪽은 gfxstream이 흉내 낸다 | 없다. gfxstream의 에뮬레이트 목록(`kEmulatedDeviceExtensions`)에 있어 문제되지 않는다 |
| `VK_KHR_swapchain` | 항상 켠다(`releaseColorBufferForGuestUse`의 레이아웃 전환) | 있다(Win32 WSI) |
| `VK_KHR_timeline_semaphore`, `VK_KHR_synchronization2`, `VK_KHR_dynamic_rendering` | 게스트가 쓰면 그대로 넘긴다(패치 0033은 sync2의 큐 계열 변환) | 있다 |
| `VK_EXT_descriptor_indexing` | 게스트 앱이 쓴다 | Shader Model 6.6 이상에서만 |
| `VK_KHR_sampler_ycbcr_conversion` | 있으면 켠다. 없으면 gfxstream의 YCbCr 흉내(`isYcbcrEmulationEnabled`)가 가짜 변환 핸들을 준다 | 없다(`samplerYcbcrConversion = false`) |
| `VK_EXT_external_memory_host` | `VulkanAllocateHostMemory`, R42의 영역 들이기 | `ID3D12Device13`이 있을 때만(`OpenExistingHeapFromAddress1`) |
| `VK_EXT_private_data`, `VK_EXT_robustness2` | 있으면 켠다 | 확장 없음(1.3 기능 `privateData`만 참) |
| ETC2, ASTC LDR | 없으면 gfxstream이 계산 셰이더로 푼다(`emulateTextureEtc2`, `emulateTextureAstc`) | 둘 다 없다. BC만 있다 |
| 장치 LUID | D24의 GPU 고르기(패치 0007) | `deviceLUIDValid = true`, DXCore의 어댑터 LUID |

- Dozen에 없는 그 밖의 기능: `tessellationShader`, `logicOp`, `dualSrcBlend`, `multiViewport`, `fullDrawIndexUint32`, `shaderStorageImageMultisample`, 희소 리소스, `vulkanMemoryModel`. 그래서 그 위의 ANGLE은 OpenGL ES 3.2(테셀레이션이 필요하다)를 내지 못하고 3.1까지일 것으로 본다. 게임 대부분은 ES 3.0, 3.1이지만, 3.2나 Vulkan 테셀레이션을 요구하는 앱은 Dozen에서 돌지 않는다.
- DSA 렌더러 자신의 요구. `dsa_gfx_display.cpp`의 `import_target`은 합성기가 `D3D11_RESOURCE_MISC_SHARED_NTHANDLE`로 만든 `DXGI_FORMAT_R8G8B8A8_UNORM` 텍스처를 `VK_EXTERNAL_MEMORY_HANDLE_TYPE_D3D11_TEXTURE_BIT`로 들이고, `vkGetMemoryWin32HandlePropertiesKHR`, 전용 할당, `OPTIMAL` 타일링 이미지를 쓴다. Dozen의 `dzn_GetMemoryWin32HandlePropertiesKHR`는 그 핸들을 `ID3D12Device::OpenSharedHandle`로 열어 `ID3D12Resource`로 받고, 할당은 `imported_from_d3d11`일 때 그 형식을 허용한다. 렌더러는 복사가 끝난 것을 CPU에서 펜스로 기다리고 콜백을 부르므로 API를 건너는 세마포어는 필요 없다. 곧 태스크 창 경로는 코드상 선다.
- YUV ColorBuffer(패치 0019)는 `supportsYuvColorBuffer(NV12, YV12)`가 참일 때만 다중 평면 형식을 쓴다. Dozen에는 다중 평면 형식이 없을 것이므로 예전 경로로 돌아갈 것으로 본다. 실행해서 확인해야 한다.

### 2. 하드웨어 하한

- Dozen이 요구하는 것. `d3d12_create_device`는 `D3D_FEATURE_LEVEL_11_0`으로 장치를 만든다. 리소스 바인딩 등급(Tier 1, 2, 3)은 한도 값만 바꾸고 거절하지 않는다. 셰이더는 SPIR-V에서 NIR을 거쳐 DXIL로 만들므로 드라이버가 Shader Model 6.0(DXIL)을 받아야 한다. `dzn_physical_device_cache_caps`가 묻는 셰이더 모델은 6.1부터이고, 바인딩 없는 디스크립터(descriptor indexing, buffer device address)는 6.6부터다. 6.6 아래에서는 디스크립터를 그릴 때마다 복사하는 길을 쓴다.
- 기기별 판정.

| 기기 | Windows Vulkan | D3D12 | Dozen |
|---|---|---|---|
| Intel Haswell(Iris Pro 5200, HD 4600 등) | 없다 | 15.40.44.5107부터 꺼짐. 15.40.42.5063 이하로 내리면 FL 11_1이지만 보안 문제가 있고, 2016년 드라이버라 Shader Model 6을 받는지 확인하지 못했다 | GPU로는 안 된다. WARP만 |
| Intel Broadwell(Gen8, HD 5500 등) | 없다(Intel Windows Vulkan은 Gen9부터) | FL 11_1, 공개 사양은 Shader Model 5.1 | Shader Model 6을 받는지 확인하지 못했다. 받지 않으면 안 된다 |
| Intel Skylake 이후, AMD GCN 이후, NVIDIA Kepler 이후 | 있다 | 있다 | 필요 없다(네이티브가 먼저) |
| AMD TeraScale, NVIDIA Fermi | 없다 | TeraScale은 없다. Fermi는 확인하지 못했다 | 대부분 안 된다 |
| Snapdragon X(Adreno X1) | 있다(Qualcomm 드라이버) | 있다 | 필요 없다 |
| 그 전의 Snapdragon(7c, 8cx) | 기기와 드라이버마다 다르다. 확인하지 못했다 | 있다 | 후보. 호환 팩이 이 기기들을 겨냥했다 |
| Hyper-V GPU-P 게스트, Azure의 GPU 분할 VM | 게스트에 공급사 Vulkan ICD가 없는 경우가 많다 | 있다 | 후보. 단, DSA가 그 안에서 또 VM을 띄우려면 중첩 가상화가 있어야 한다 |
| GPU 없는 VM, 원격 데스크톱 서버, Microsoft 기본 렌더링 드라이버 | 없다 | WARP | WARP |
| VMware SVGA 게스트 | 없다 | 게스트는 D3D 10/11급으로 보고된다 | 안 된다(WARP만) |

  곧 Dozen이 GPU 가속으로 살리는 기기는 생각보다 좁다(옛 Snapdragon, GPU 분할 VM, Broadwell은 확인 필요). 넓게 살리는 것은 "WARP로라도 돈다"이다.
- WARP. `dzn_physical_device_get_properties`는 WARP를 `VK_PHYSICAL_DEVICE_TYPE_CPU`로 알린다. WARP는 Windows에 들어 있고(이 PC의 `System32\d3d10warp.dll`) Shader Model 6.x를 받는다. Mesa 자신의 CI가 Dozen의 Vulkan CTS를 WARP에서 돌렸다(`DZN_DEBUG=warp`, 2022-2023년 커밋과 MR !20361의 기록. 지금도 도는지는 확인하지 못했다). WSA가 Haswell에서 무엇으로 그렸는지는 확인하지 못했지만, 이슈의 사용자가 적은 "소프트웨어 ASTC 디코딩과 심한 끊김"은 WSA도 그 기기에서 GPU 가속이 약했다는 뜻으로 읽힌다. WARP 위의 Dozen은 그 기기에서 "돈다"는 WSA 수준을 맞추는 길이다.

### 3. 싣는 방법

- 빌드. Mesa를 고정 리비전으로 받아(gfxstream의 `fetch.sh`와 같은 방식, `.scratch`에) `meson setup -Dvulkan-drivers=microsoft-experimental -Dgallium-drivers= -Dopengl=false -Dplatforms=windows`처럼 Vulkan 드라이버만 MSVC로 빌드한다. 의존은 DirectX-Headers(meson wrap), Python의 mako, SPIR-V 헤더다. 산출물은 `vulkan_dzn.dll`과 `dzn_icd.<arch>.json`이다. x64와 arm64를 따로 만든다(FR-27). LLVM은 필요 없다(DXIL은 Mesa 자신의 NIR 백엔드가 만든다). 크기는 재지 못했다. 첫 CI 빌드에서 잰다.
- 라이선스. Mesa의 Dozen과 그것이 링크하는 NIR, spirv_to_dxil, Vulkan 런타임은 MIT다. Apache-2.0과 함께 싣는 데 문제가 없다. 걸리는 것은 실행 때 여는 `dxil.dll`이다(결론 2). DXC는 2025년에 검증기 해시를 공개했고 1.8.2505부터 컴파일러가 내부 검증기(공개 소스)를 쓰지만, Mesa가 여는 외부 검증기 `dxil.dll`은 여전히 닫힌 부분이 섞인 바이너리다. `DZN_DEBUG=experimental`은 검증기 없이 돌지만 D3D12 실험 셰이더 모델(개발자 모드)이 필요해 제품에 쓸 수 없다. D3D12 Agility SDK(`D3D12Core.dll`, `ID3D12Device13` 등)도 Microsoft 바이너리이므로 싣지 않고 시스템의 것만 쓴다.
- 고르기. 시스템에 설치하지 않는다(사용자의 Vulkan 구성을 바꾸지 않는다). 렌더러 프로세스에만 Vulkan 로더의 환경 변수를 준다. `VK_DRIVER_FILES`는 다른 드라이버를 모두 가리고, `VK_ADD_DRIVER_FILES`는 시스템 드라이버 옆에 더한다. 로더는 높은 무결성(관리자) 프로세스에서 이 변수들을 무시하는데, `dsa-gfx`는 사용자 세션에서 돌므로 걸리지 않는다. macOS 호스트가 이미 같은 방식으로 MoltenVK를 고른다(`dsa/host/platform/macos/src/gfx/process.rs`의 `VK_ICD_FILENAMES`). 로더 없이 `vulkan_dzn.dll`을 직접 열 수도 있지만, Mesa 드라이버는 `vk_icdGetInstanceProcAddr`만 내보내므로 gfxstream의 디스패치 초기화를 바꿔야 한다. 로더를 쓰는 편이 작다.
- 이미 있는 Dozen. Vulkan 로더(`loader_windows.c`)는 패키지 계열 `Microsoft.D3DMappingLayers_8wekyb3d8bbwe`(Microsoft의 OpenCL, OpenGL, and Vulkan Compatibility Pack)를 찾아 그 안의 Dozen을 드라이버로 더한다. 또 `VK_MSFT_layered_driver`로 `underlyingAPI == D3D12`인 장치를 같은 하드웨어의 네이티브 장치 뒤로 정렬한다. 곧 그 팩을 설치한 PC에서는 지금의 DSA도 Dozen 장치를 본다. 네이티브 장치가 없으면 gfxstream이 그것을 골랐을 것이다(확인하지 못했다). 팩은 Microsoft가 Store로 갱신하고 `dxil.dll`도 함께 싣는다. 그러나 Store 계정이나 winget이 있어야 하고, 판(winget 1.2404.1.0)이 오래되었을 수 있다.
- 갱신 경로. DSA가 싣는 Dozen은 DSA 릴리스와 함께 갱신한다(FR-15). Mesa 리비전을 올리는 것은 gfxstream 고정 리비전을 올리는 것과 같은 변경이다.

### 4. 성능

Dozen과 네이티브 Vulkan을 같은 기기에서 견준 공개 측정은 찾지 못했다. 코드로 보이는 비용은 셋이다. 셰이더 모델 6.6 아래에서 그릴 때마다 디스크립터를 복사한다. 파이프라인을 만들 때 SPIR-V, NIR, DXIL 변환과 `dxil.dll` 검증이 더 들어 첫 실행의 끊김이 늘 것이다. Vulkan의 렌더 패스와 일부 형식 변환을 D3D12 위에서 흉내 낸다. WARP에서는 모든 그리기가 CPU이므로 일반 앱의 스크롤도 무겁다. 숫자는 PR-3의 측정 기준(일반 앱 스크롤, OpenGL ES 게임, Vulkan 게임)으로 재야 한다. 소유자 PC에서는 Intel Arc 위의 Dozen을 강제로 골라 같은 GPU의 네이티브 드라이버와 견줄 수 있다.

### 5. DSA에 넣는 계획

1. 고르는 규칙. 렌더러(`dsa-gfx`)는 지금처럼 시스템 드라이버로 시작한다. 네이티브 장치(드라이버 ID가 `VK_DRIVER_ID_MESA_DOZEN`이 아니고 `VkPhysicalDeviceLayeredDriverPropertiesMSFT::underlyingAPI`가 NONE인 장치)가 하나도 없거나 렌더러가 Vulkan을 시작하지 못하면(패치 0012, 0014가 이미 알린다), 창 관리자가 렌더러를 `VK_ADD_DRIVER_FILES=<설치 폴더>\dzn_icd.<arch>.json`으로 다시 띄운다. 설정이 `dozen`이면 처음부터 그렇게 띄운다. 같은 LUID에 네이티브와 Dozen 장치가 함께 있으면 패치 0007의 고르기가 네이티브를 고른다. 하드웨어 D3D12 장치가 없고 WARP만 있으면 CPU 렌더링이라는 것을 로그와 사용자 알림에 남긴다. 로그 줄 예: `rendering on Intel(R) HD Graphics 5500 through Dozen (Vulkan on Direct3D 12): no GPU has a Vulkan driver`.
2. Dozen에서 꺼야 하는 것. 따로 끌 것은 없다. gfxstream이 이미 확장마다 있는지 보고 고른다(YCbCr 흉내, ETC2와 ASTC의 계산 셰이더 에뮬레이션, external fence 흉내). CPU ASTC 디코더(`AstcEmulationMode::Cpu`)는 지금처럼 쓰지 않는다. 다만 gfxstream의 YCbCr 흉내는 실제 변환을 하지 않으므로, Dozen에서는 동영상과 카메라의 YUV 버퍼가 RGB로 바뀌어 오는지(패치 0019의 예전 경로) 확인해야 한다.
3. 배포물. 설치 파일의 렌더러 옆에 `vulkan_dzn.dll`과 ICD JSON(상대 경로)을 둔다. `dxil.dll`은 아래 제안의 결정을 따른다.
4. CI. GitHub의 Windows 러너에는 GPU가 없지만 WARP는 Windows에 들어 있고, 러너 이미지에 설치된 Windows SDK에 `Redist\D3D\<arch>\dxil.dll`이 있을 것으로 본다(러너에서 확인하지 않았다. 없으면 NuGet `Microsoft.Direct3D.DXC`에서 받는다). 그래서 GPU 없이 "WARP, Dozen, gfxstream" 경로를 돌릴 수 있다. Mesa가 같은 일을 Vulkan CTS로 했다. 할 수 있는 시험: 렌더러가 Dozen 위에서 시작한다(`test_host_renderer.py`는 이미 `VK_DRIVER_FILES`를 다룬다), 합성기 없이 D3D11 공유 텍스처를 만들어 태스크 하나의 프레임을 받고 픽셀을 비교한다, ETC2와 ASTC 텍스처를 올려 GPU 에뮬레이션의 픽셀을 비교한다, Vulkan CTS의 부분 집합. 지금까지 렌더러를 그리는 데까지 시험하는 CI가 없었으므로 그래픽 회귀를 잡는 첫 자동 시험이 된다. 러너의 WARP가 오래되었으면 NuGet `Microsoft.Direct3D.WARP`(시험과 개발 용도 라이선스)를 시험에서만 쓴다. Dozen 빌드는 Mesa 리비전을 키로 캐시한다. 지금의 CI 정책(시험은 손으로 시작)에 맞춰 `checks.yml`의 입력 하나로 둔다.
5. 위험.
   - 적합하지 않은 구현이다. CTS 통과율이 높아도 앱마다의 렌더링 오류가 남을 수 있다. 네이티브가 있는 기기에서는 쓰지 않는 것이 이 위험을 줄인다.
   - OpenGL ES 3.2와 테셀레이션이 없다. 그것을 요구하는 게임은 Dozen에서 돌지 않는다.
   - `dxil.dll`의 라이선스(NFR-7).
   - 셰이더 변환 비용과 첫 실행 끊김. 게스트의 파이프라인 캐시가 얼마나 줄이는지는 재야 한다.
   - WARP에서는 CPU 사용률이 높고, CPU 사용률과 대기 CPU(NFR-3)를 쓰는 동안은 지키지 못한다. 쉬는 동안(Doze)은 그리지 않으므로 영향이 없다.
   - Haswell 사용자에게 "GPU 가속"을 약속할 수 없다. 알림 문구가 정직해야 한다.
   - Mesa 업스트림의 Dozen 개발 속도가 느리다. 필요한 수정은 DSA 패치로 들고 다니게 될 수 있다(gfxstream과 같은 방식).

### 6. 제안(소유자 승인 전, INTENT와 SPEC은 바꾸지 않았다)

**INTENT D4에 더할 항목(안).**

> - **Windows Vulkan 드라이버가 없는 GPU에서는 호스트 Vulkan으로 Dozen을 쓴다.** Dozen은 Mesa의 Vulkan on D3D12 드라이버(MIT)다. 바뀌는 것은 호스트의 Vulkan 구현뿐이고, 게스트, ANGLE, gfxstream 원격 경로는 그대로다. 렌더러는 네이티브 Vulkan 장치가 없을 때나 설정으로 고를 때만 Dozen을 쓴다. Dozen은 Khronos 적합 구현이 아니고 테셀레이션, ETC2와 ASTC, YCbCr 변환이 없어서, 그 위에서 OpenGL ES는 3.1까지이고 압축 텍스처는 gfxstream이 GPU 계산 셰이더로 푼다. D3D12 하드웨어 장치도 없는 GPU(Intel Haswell)에서는 Windows의 WARP 위에서 CPU로 그리며, 사용자에게 그렇게 알린다.
> - 검토한 대안: 두 번째 안드로이드 그래픽 경로(OpenGL ES를 호스트 D3D11이나 GL로 보내기). 소유자가 2026-11-15에 거절했다. 경로가 둘이 되면 모든 그래픽 수정과 시험이 두 벌이 된다.
> - 검토한 대안: CPU ASTC 디코딩. 소유자가 원하지 않는다. GPU가 있는 기기에서 CPU를 쓰고, 큰 텍스처에서 끊긴다.
> - 검토한 대안: SwiftShader나 lavapipe(CPU Vulkan). WARP 위의 Dozen과 같은 CPU 렌더링이면서, D3D11 공유 텍스처를 들이지 못해 DSA의 태스크 창 경로가 서지 않는다.

**SPEC PR-3에 더할 항목(안).**

> - 렌더러는 네이티브 Vulkan 장치(Dozen이 아니고, D3D12 위에 겹친 드라이버가 아닌 장치)가 없으면 DSA가 함께 싣는 Dozen으로 다시 시작한다. 설정 `vulkan_driver`는 `auto`(기본), `native`(Dozen을 쓰지 않는다), `dozen`(시험과 비교용)이다. 같은 GPU에 네이티브와 Dozen 장치가 함께 보이면 네이티브를 고른다. Dozen으로 렌더링하면 합성기 로그에 GPU, Dozen이라는 것, 그 이유를 남긴다. 하드웨어 D3D12 장치가 없어 WARP로 렌더링하면 사용자에게 소프트웨어 렌더링이라고 한 번 알린다.
> - 수용 기준: 장치 목록(네이티브만, 네이티브와 같은 LUID의 Dozen, Dozen만, WARP만, 없음)과 설정이 주어지면, 고르기 규칙이 기대한 장치를 고르고 그 이유를 알린다. (단위 시험)
> - 수용 기준: GPU 없는 Windows CI 러너에서 렌더러가 WARP 위의 Dozen으로 시작해, D3D11 공유 텍스처로 태스크 프레임 하나를 넘기고 픽셀이 기대와 같다. ETC2와 ASTC 텍스처가 GPU 에뮬레이션으로 기대한 픽셀이 된다. Vulkan CTS의 정해진 부분 집합이 기록한 실패 목록 밖에서 통과한다.
> - 수용 기준: 소유자 PC에서 설정 `dozen`으로 OpenGL ES 앱 하나와 Vulkan 앱 하나가 태스크 창에 올바르게 그려지고, PR-3의 세 측정을 같은 GPU의 네이티브 드라이버와 함께 기록한다. 네이티브 Vulkan이 없는 실기(예: Broadwell 또는 옛 Snapdragon)를 구하면 같은 확인을 그 기기에서도 한다. (수동 확인)

**NFR-7에 필요한 결정(셋 중 하나).**

1. Microsoft가 재배포를 허락한 DirectX 구성 요소 `dxil.dll` 하나를 예외로 두고 싣는다. 비용: "모든 구성 요소의 소스가 공개"라는 약속에 예외가 하나 생긴다. 얻는 것: 설치만으로 Dozen이 돈다.
2. 싣지 않고, Microsoft의 Compatibility Pack(Store, winget)이 설치되어 있으면 그 Dozen과 `dxil.dll`을 쓴다(로더가 이미 찾는다). 없으면 설정 앱이 그 팩을 설치하라고 안내한다. 비용: Vulkan 드라이버 없는 기기의 사용자가 따로 설치해야 하고, Dozen의 판을 DSA가 정하지 못한다. 얻는 것: NFR-7이 그대로다.
3. DSA가 Dozen만 싣고 `dxil.dll`은 사용자의 Windows SDK나 팩에서 찾는다. 2와 비용이 같고 얻는 것이 적다.

제안은 2를 먼저 하고(코드가 가장 작고 NFR-7을 지킨다), 1은 소유자가 예외를 허락할 때 더하는 것이다. 어느 것이든 CI의 시험(위 4)은 러너의 Windows SDK에 있는 `dxil.dll`로 돌 수 있다.

### 확인하지 못한 것

- 최신 Mesa(26.2)의 Dozen 기능 목록. 읽은 소스는 25.0-devel이다. 그 뒤에 YCbCr, 테셀레이션, external fence가 들어왔는지는 Mesa의 `docs/features.txt`나 소스로 다시 봐야 한다.
- Broadwell과 옛 Snapdragon에서 D3D12 드라이버가 Shader Model 6을 받는지. 그 기기의 `D3D12_FEATURE_SHADER_MODEL` 질의 결과(사용자 보고)가 필요하다.
- gfxstream의 ETC2, ASTC 계산 셰이더가 Dozen에서 도는지(저장 이미지 형식과 형식 바꾸기 뷰). 실행해야 안다.
- Compatibility Pack의 Dozen 판과 x64 지원, 그리고 그 팩이 설치된 PC에서 지금의 DSA가 Dozen을 고르는지.
- `vulkan_dzn.dll`의 크기와 렌더러 메모리(NFR-1)에 더하는 양.
- WSA가 Haswell에서 무엇으로 그렸는지.

## R48. 글자 토스트가 보이지 않은 까닭과 앱 창 안에 그리는 길: 상태 표시줄로 오는 `showToast` (FR-38)

**기준.** 2026-11-15 소유자 PC(Android 17 이미지)에서 안드로이드 설정의 "빌드 번호"를 누르면 `dumpsys notification`의 Toast Queue에 `TextToastRecord{... com.android.settings/1000 isSystemToast=true ... duration=0}`이 들어갔다가 사라지고, `TYPE_TOAST` 창은 한 번도 생기지 않았다. 소유자가 같은 날 정했다: 호스트 알림이 아니라 그 앱의 창 안에, 앱이 청한 모양으로 그린다(FR-38). 이 조사는 소스만 읽었다. 기기는 만지지 않았고, 에이전트는 빌드하거나 실행하지 않았다. 프레임워크 소스는 `framework-lock.json`이 고정한 `frameworks/base` 두 커밋(Android 16 `45034f06`, Android 17 `94b4c163`)을 android.googlesource.com에서 읽었다. 그 페이지는 줄 번호를 주지 않으므로 아래는 파일과 메서드로 적는다.

### 본 것

- **앱 쪽**(`core/java/android/widget/Toast.java`, 17): `show()`는 호환성 변경 `CHANGE_TEXT_TOASTS_IN_THE_SYSTEM`(147798919, `@EnabledAfter(targetSdkVersion = Q)`)이 켜져 있고 사용자 지정 뷰가 없으면 `service.enqueueTextToast(pkg, mToken, mText, mDuration, isUiContext, displayId, callback)`을 부른다. 위치 값은 넘기지 않는다. `setGravity`와 `setMargin`은 글자 토스트에서 "값이 쓰이지 않는다"는 오류만 남기고, 문서는 안드로이드 11 이상 대상 앱에서 아무 일도 하지 않는다고 적는다. 기본 위치는 `Toast` 생성자가 `config_toastDefaultGravity`와 `toast_y_offset`에서 읽는다. 변경이 꺼진 앱(Q 이하 대상)은 `ToastPresenter.getTextToastView(context, text)`로 뷰를 스스로 만든다.
- **알림 관리자 쪽**(`services/core/java/com/android/server/notification/toast/TextToastRecord.java`, 17): `show()`는 `mStatusBar.showToast(uid, pkg, token, text, windowToken, getDuration(), mCallback, displayId)`를 부르고 참을 돌려준다. `mStatusBar`(`StatusBarManagerInternal`)가 없을 때만 거짓이다. `hide()`는 `mStatusBar.hideToast(pkg, token)`이다. 다른 길은 없다.
- **상태 표시줄 서비스**(`services/core/java/com/android/server/statusbar/StatusBarManagerService.java`, 17): `showToast`와 `hideToast`는 `runWithStatusBarIfPresent(bar -> bar.showToast(...))`로 등록된 `IStatusBar` 하나(`mBar`)에 그대로 넘긴다. `registerStatusBar`와 `registerStatusBarForAllDisplays`는 `STATUS_BAR_SERVICE` 권한을 확인하고 `mBar = bar`로 둔 뒤 죽음 알림을 걸고 `notifyBarAttachChanged()`를 부른다. 그것이 하는 일은 전역 동작 메뉴가 쓸 수 있는지 알리기(`onGlobalActionsAvailableChanged(mBar != null)`)와 UDFPS, 생체 인식 콜백을 다시 거는 것뿐이다. 이 파일에서 `mBar != null`을 상태 표시줄이나 내비게이션 바가 보인다는 뜻으로 쓰는 곳은 없고, 등록이 창 관리자를 부르지도 않는다.
- **DSA 에이전트는 이미 그 상태 표시줄이다.** FR-22의 제목 표시줄 색 때문에 `AndroidSystemBars`가 `registerStatusBarForAllDisplays`로 등록되어 있고, 그 바인더는 `onSystemBarAttributesChanged`만 읽고 나머지 호출은 받은 것으로 치고 버렸다. 그래서 `showToast`는 에이전트까지 왔다가 버려졌고, 알림 관리자는 보였다고 여겨 제 시간이 지나면 기록을 큐에서 뺐다. 이것이 소유자 PC에서 본 그대로다. 시스템 화면 디자인 조사의 "토스트" 항목이 "SystemUI가 없어 어디에도 그려지지 않는다"고 적은 것은 결과는 맞고 까닭이 덜 정확했다: 받는 쪽이 없는 것이 아니라 받는 쪽(에이전트)이 그리지 않았다.
- **`IStatusBar.aidl`**(16과 17이 같다): `oneway interface IStatusBar`, `showToast(int uid, String packageName, IBinder token, CharSequence text, IBinder windowToken, int duration, @nullable ITransientNotificationCallback callback, int displayId)`, `hideToast(String packageName, IBinder token)`.
- **`ToastPresenter`**(`core/java/android/widget/ToastPresenter.java`, 16과 17이 같다): 생성자 `(Context, IAccessibilityManager, INotificationManager, String packageName)`, `show(View, IBinder token, IBinder windowToken, int duration, int gravity, int xOffset, int yOffset, float horizontalMargin, float verticalMargin, ITransientNotificationCallback)`, `hide(ITransientNotificationCallback)`, 정적 `getTextToastView(Context, CharSequence)`와 `getTextToastViewWithIcon(Context, CharSequence, Drawable)`. `createLayoutParams`는 `TYPE_TOAST`, `WRAP_CONTENT`, `FLAG_KEEP_SCREEN_ON | FLAG_NOT_FOCUSABLE | FLAG_NOT_TOUCHABLE`, `Animation_Toast`를 준다. `adjustLayoutParams`는 창의 `packageName`을 생성자에 준 컨텍스트의 패키지(`mContextPackageName`)로, `hideTimeoutMilliseconds`를 긴 토스트 7000, 짧은 토스트 4000으로 둔다. `show`는 뷰를 붙이고 접근성 이벤트(`TYPE_NOTIFICATION_STATE_CHANGED`, 클래스 `android.widget.Toast`, 패키지는 생성자의 `packageName`)를 보낸 뒤 `callback.onToastShown()`을 부른다. `hide`는 `removeViewImmediate`, `mNotificationManager.finishToken(mPackageName, mToken)`, `callback.onToastHidden()` 순서다. 컨텍스트는 약한 참조로 잡는다.
- **SystemUI가 하는 일**(`packages/SystemUI/src/com/android/systemui/toast/ToastUI.java`, `SystemUIToast.java`, 17): 디스플레이 컨텍스트로 `ToastPresenter`를 만들고, 레이아웃 매개변수를 신뢰된 오버레이로 표시한 뒤(터치가 지나가게) `show`를 부른다. 새 토스트가 오면 떠 있던 것을 먼저 숨기고, `hideToast`는 패키지와 토큰이 지금 것과 같을 때만 따른다. 뷰는 SystemUI 자신의 `text_toast` 레이아웃이다. 앱이 안드로이드 12 미만을 대상으로 하면 두 줄 제한을 풀고 아이콘을 숨긴다. 아니면 `getBadgedIcon`의 아이콘을 보이는데, 시스템 앱(`FLAG_SYSTEM | FLAG_UPDATED_SYSTEM_APP`)은 실행 인텐트가 있을 때만이다(`showApplicationIcon`).
- **접근성 이벤트의 패키지 이름**(`services/accessibility/java/com/android/server/accessibility/AccessibilitySecurityPolicy.java`, 17, `resolveValidReportedPackageLocked`): 보낸 쪽이 시스템 uid도 아니고 그 패키지의 주인도 아니면 `ACT_AS_PACKAGE_FOR_ACCESSIBILITY` 권한이 있을 때만 그 이름을 그대로 둔다. 없으면 보낸 쪽 uid의 첫 패키지로 바꾼다. 에이전트의 FR-18 안내는 이벤트의 패키지로 태스크를 고르므로(`AccessibilityExport.announce`), 권한 없이는 토스트 안내가 에이전트의 이름으로 와서 그 앱의 태스크를 찾지 못한다.
- **hwcomposer**(`dsa/guest/hwcomposer/src/task_layout.h`): 층은 창 종류가 아니라 자리로 태스크에 나뉜다. 태스크의 경계가 층의 프레임을 통째로 담아야 하고, 경계에 걸친 층은 어느 창에도 가지 않는다. 토스트 창은 디스플레이 수준의 창이라 모든 태스크 위에 있고, 한 태스크의 경계 안에 통째로 있으면 그 태스크의 맨 위 층이 된다. hwcomposer와 호스트 합성기는 고칠 것이 없다. 입력은 호스트가 태스크 좌표로 보내고 에이전트가 디스플레이에 주입하므로, 터치할 수 없는 토스트 창은 입력 경로에도 없다.

### 고른 길

`services.jar`를 고치지 않는다. 에이전트의 상태 표시줄 바인더가 `showToast`와 `hideToast`의 트랜잭션 번호를 스텁에서 찾아(이미 `onSystemBarAttributesChanged`에 쓰는 방법) 인자를 읽고, 프레임워크의 `ToastPresenter`로 그린다. 새로 등록하는 것이 없으므로 새로 켜지는 동작도 없다.

- 뷰: `ToastPresenter.getTextToastView`(아이콘을 보일 앱이면 `getTextToastViewWithIcon`)를 그 앱의 패키지 컨텍스트로 부른다. 앱이 스스로 그리는 토스트와 같은 코드이므로 FR-33의 오버레이(`transient_notification`, `toast_frame`)가 그대로 적용된다. 테마는 태스크 맨 위 액티비티의 것, 밀도는 태스크의 것이다. 제한된 컨텍스트(`CONTEXT_RESTRICTED`)라 앱의 글꼴이나 코드를 에이전트 프로세스에 올리지 않는다. 스플래시 화면이 같은 방식으로 앱의 테마를 읽는다.
- 창의 주인: `ToastPresenter`의 컨텍스트는 에이전트의 것이어야 한다. 창 관리자는 토스트 창에 `OP_TOAST_WINDOW`를 창의 uid와 패키지 짝으로 시작하므로, 창의 `packageName`이 붙이는 프로세스의 것이 아니면 창을 숨긴다. SystemUI도 자기 컨텍스트를 쓴다.
- 자리: 모든 태스크가 한 디스플레이의 프리폼 창이고 토스트 창은 디스플레이를 기준으로 놓이므로, 에이전트가 뷰를 미리 재어(`AT_MOST` 태스크 크기) 프레임워크의 기본 위치를 태스크의 경계에 적용한 자리(`toastFrame`, `Gravity.apply`와 같은 계산)를 구하고, `TOP | LEFT`와 그 좌표, 잰 크기를 그대로 창에 준다. 인셋에 맞추지 않게 해서(`setFitInsetsTypes(0)`) 좌표가 디스플레이의 모서리에서 시작한다. 크기를 고정하는 까닭은 `WRAP_CONTENT` 창을 `ViewRootImpl`이 재는 방법이 에이전트의 측정과 달라질 수 있어서다.
- 따라가기: 토스트가 떠 있는 동안 100 ms마다 태스크를 읽어, 경계가 바뀌면 다시 재어 `updateViewLayout`으로 옮기고, 태스크가 끝나면 숨긴다.
- 시간과 큐는 알림 관리자의 것이다. 에이전트는 시간을 재지 않는다.

### 버린 길

- **`services.jar` 패치**(알림 관리자가 다른 곳에 그리게): 필요가 없고, Android 17의 서비스 소스 빌드가 지금 깨져 있어 실을 수 없다.
- **앱이 스스로 그리게 하는 호환성 변경 끄기**(`CHANGE_TEXT_TOASTS_IN_THE_SYSTEM`을 모든 앱에서 끔): 앱이 그리는 토스트 창은 앱의 것이라 에이전트가 자리를 정할 수 없고, 디스플레이의 아래 가운데에 놓여 그 자리의 다른 태스크 창에 들어가거나 경계에 걸쳐 사라진다. 릴리스 빌드에서 디버그할 수 없는 앱의 변경을 덮어쓸 수 있는지도 확인하지 못했다.
- **프레임워크 설정이나 오버레이**: `TextToastRecord.show()`에는 상태 표시줄 말고 다른 갈래가 없다. 바꿀 설정이 없다.
- **상태 표시줄을 하나 더 등록**: 상태 표시줄 서비스는 하나(`mBar`)만 잡으므로 두 번째 등록은 첫 번째를 밀어내 FR-22의 보고가 끊긴다. 같은 바인더에서 받는다.
- **호스트 알림**: 소유자가 받지 않았다. 앱의 화면에 뜨는 것을 다른 곳에 띄우는 일이기 때문이다.
- **창 관리자의 gravity만으로 놓기**(디스플레이 기준 오프셋으로 환산): 토스트의 크기를 모르면 창이 작을 때 경계 안에 넣을 수 없다.

### 대가와 남은 것

- 창이 최소화된 앱의 토스트는 그 창 안에 그려지므로, 사용자가 다른 창을 보고 있으면 보지 못한다. FR-38이 그렇게 정했다.
- 토스트가 떠 있는 동안(보통 2초에서 3.5초) 100 ms마다 태스크 목록을 한 번 읽는다.
- 앱이 스스로 그리는 토스트(사용자 지정 뷰, 안드로이드 10 이하 대상)는 여전히 디스플레이를 기준으로 놓인다. 그 창은 앱의 것이라 이 길로는 옮길 수 없다. 디스플레이의 아래 가운데가 어느 태스크의 경계 안이냐에 따라 다른 앱의 창에 보이거나 보이지 않을 수 있다. FR-38이 다루지 않는 토스트라 소유자에게 따로 보고한다.

### 확인하지 못한 것

- 기기에서 아무것도 돌리지 않았다. 에이전트는 이 PC에서 컴파일하지도 않았다(Kotlin은 CI가 빌드한다).
- `NotificationManagerService`의 큐와 시간(`showNextToastLocked`, `cancelToastLocked`, `finishToken`, 접근성 시간 제한을 더하는 곳)과 창 관리자의 토스트 규칙(`WindowManagerService.addWindow`의 `TYPE_TOAST` 토큰 검사, uid마다 토스트 창 하나, `OP_TOAST_WINDOW`, 창 숨김 시간)은 고정한 커밋에서 다시 읽지 못했다. 파일이 커서 페이지가 잘린다. 위의 설명은 AOSP의 알려진 동작이고, 소유자 PC의 관찰(기록이 큐에 들어갔다가 제 시간에 빠짐)과 맞는다.
- `ACT_AS_PACKAGE_FOR_ACCESSIBILITY`가 플랫폼 서명으로 주어지는 권한인지(`core/res/AndroidManifest.xml`)는 페이지가 잘려 읽지 못했다. SystemUI가 같은 목적으로 가진 권한이다. 주어지지 않으면 토스트는 그대로 보이고, 스크린 리더 안내만 듣는 태스크 중 첫 태스크로 간다.
- `Animation_Toast`의 들어오는 움직임이 층의 프레임을 태스크 경계 밖으로 내는지. 그렇다면 그 몇 프레임 동안 토스트가 창에 없다가 나타난다.

### 기기에서 확인하는 법

- `adb logcat -s DsaAgent`: 토스트마다 `the toast of <패키지> is shown in task <번호>`가 나온다. 열린 앱 창이 없으면 `no app window is open for the toast of <패키지>; it is not drawn`이다. `this framework's status bar takes no text toasts`나 `could not read a text toast`가 나오면 바인더 쪽이, `this framework could not draw the toast`가 나오면 `ToastPresenter` 쪽이 맞지 않는 것이다.
- 토스트가 떠 있는 동안 `adb shell dumpsys window windows`에서 제목이 `Toast`인 창을 찾는다: `ty=TOAST`, 패키지는 에이전트(`io.github.thisisthepy.dsa.agent`), 프레임이 그 태스크의 경계 안에 있다. `adb shell dumpsys notification`의 Toast Queue에는 `TextToastRecord`가 그 시간 동안 있다가 빠진다.
- `adb shell dumpsys SurfaceFlinger --list`에 `Toast` 층이 있는지 본다.

## R49. 설정의 "안전 및 긴급 상황" 화면에서 설정 앱이 끝난 까닭: 이미지에 없는 앱의 제공자를 부른다 (FR-1)

**기준.** 2026-11-15 소유자 PC(Android 17 `16373615`)에서 설정의 하위 화면을 열자 설정 앱이 끝났다. logcat: `IllegalArgumentException: Unknown authority com.android.emergency.gesture`, `ContentResolver.call` ← `EmergencyNumberUtils.getEmergencyGestureEnabled` ← `EmergencyGestureEntrypointPreferenceController.getSummary` ← `updateState` ← `DashboardFragment.updatePreferenceStates` ← `onResume`. 기기는 만지지 않았다.

### 확인한 자료
- 두 빌드의 매니페스트가 고정한 커밋의 소스: `packages/apps/Settings`(16은 `f6ec09af`, 17은 `213829fb`), `frameworks/base/packages/SettingsLib`(`45034f06`, `94b4c163`), `packages/apps/EmergencyInfo`의 `AndroidManifest.xml`(`ab6c39cf`, `1e17ffd9`). `.scratch/settings-subpages/fetch.sh`로 받았다.
- 두 빌드의 실제 `Settings.apk`(R20에서 받은 것): 리소스 표의 이름과, make-image.py의 dex 읽기 함수로 푼 메서드.

### 찾은 것
- 제공자 `com.android.emergency.gesture`는 EmergencyInfo(`com.android.emergency`)의 `EmergencyGestureContentProvider`다(`AndroidManifest.xml:181-184`). 이미지는 전화가 없어 이 앱을 뺀다(`UNNEEDED_APPS`).
- 화면은 `res/xml/emergency_settings.xml`(안전 및 긴급 상황, `EmergencyDashboardFragment`)이고, 항목은 `gesture_emergency_summary`(29-35행)다. 컨트롤러 `EmergencyGestureEntrypointPreferenceController`의 `getAvailabilityStatus`(81-92행)는 `R.bool.config_show_emergency_gesture_settings`가 거짓이면 `UNSUPPORTED_ON_DEVICE`를 돌려준다. 기본값은 참이다(`res/values/config.xml`, 17은 610행, 16은 583행). `getSummary`(95-100행)가 `EmergencyNumberUtils.getEmergencyGestureEnabled`(SettingsLib `EmergencyNumberUtils.java:149-153`)를 부르고, 그 안의 `ContentResolver.call`은 제공자가 없으면 예외를 던진다. 16과 17의 코드와 줄 번호가 같다.
- `DashboardFragment.updatePreferenceStates`(453-479행)는 `isAvailable()`이 거짓인 컨트롤러를 건너뛴다. 그래서 값을 거짓으로 두면 항목이 화면에서 빠지고 `getSummary`도 돌지 않는다. 컨트롤러의 생성자는 제공자를 부르지 않는다.
- 그 항목 뒤의 화면(`EmergencyGestureSettings`, `emergency_gesture_settings.xml`)은 값이 거짓이어도 열리면 끝난다. `EmergencyGesturePreferenceController.displayPreference`(66행)가 사용 가능 여부를 보지 않고 `isChecked`(71행)를 부르고, `EmergencyGestureNumberOverridePreferenceController.onStart`(90행)가 그 제공자에 관찰자를 등록한다(없는 제공자에 등록하면 Android 8 이상을 대상으로 하는 앱에는 `SecurityException`). 이 화면에 가는 길은 위 항목뿐이고(매니페스트에 액티비티가 없고, `emergency_gesture_settings_package`는 비어 있고, 항목이 없으면 검색 색인도 꺼진다) 항목이 숨으면 사용자는 닿지 못한다.
- `EmergencyNumberUtils`를 쓰는 곳은 Settings의 `emergency/` 패키지뿐이다. 제스처, 전원 메뉴, 보안 화면, 슬라이스는 부르지 않는다.
- 같은 종류의 다른 문제(감사): `ContentResolver.call`, `acquire*ContentProviderClient`, `insert/update/delete`를 Settings와 SettingsLib 전체에서 찾았다. 빠진 앱의 제공자를 부르는 곳은 위 하나다. 그 밖에 하나를 찾았다. 디스플레이 화면의 "밝기 수준"을 누르면 `ACTION_SHOW_BRIGHTNESS_DIALOG`를 `com.android.systemui`로 지정해 확인 없이 시작한다(17 `BrightnessLevelPreferenceController.java:150-170`과 `BrightnessLevelPreference.kt:204-219`, 16 같은 파일의 152-161행, 옛 `BrightnessPreference.java:34`). SystemUI는 이미지에 없으므로 `ActivityNotFoundException`으로 설정 앱이 끝난다. 실제 dex에서 16은 `Context.startActivityForResult`, 17은 `Context.startActivityAsUser`를 부른다.
- 안전하다고 본 것: `MoreSettingsPreferenceController`와 `EmergencyInfoPreferenceController`(`queryIntentActivities`로 확인), `EmergencyBroadcastPreferenceController`(예외를 잡는다), 잠금 화면 사용자화 제공자(`query`뿐이고 null과 예외를 처리), 배경 화면과 화면 보호기와 TTS와 맞춤법 검사기(목록이 비면 항목을 숨긴다), 전화 관련 컨트롤러(`CarrierConfigCache`와 구독 목록의 null 처리), 블루투스 화면의 `AlwaysDiscoverable`(백그라운드 스레드의 Future 안).

### 고친 것
- Settings 오버레이가 `bool/config_show_emergency_gesture_settings`를 거짓으로 둔다(`SETTINGS_OVERLAY_BOOLEANS`). 두 빌드의 `Settings.apk` 리소스 표에 이 이름이 있다. 없는 빌드에서는 오버레이를 만들지 않고 멈춘다.
- 항목 뒤의 코드도 막는다(`SETTINGS_CODE_WITHOUT_REMOVED_APPS`, dex 편집). `getEmergencyGestureEnabled`와 `getEmergencyGestureSoundEnabled`는 바로 거짓을 돌려주고, `onStart`의 `registerContentObserver` 호출은 건너뛴다. 전화가 없는 게스트에서 긴급 제스처는 꺼져 있는 것이 맞는 답이다.
- 밝기 수준: 세 메서드의 대화 상자 시작 호출을 건너뛴다. 눌러도 아무것도 시작하지 않는다. 이 편집만으로는 아무 일도 하지 않는 줄이 남았으므로, 아래 "밝기 줄 숨기기"에서 줄 자체를 뺀다(2026-11-15 소유자 결정). 세 편집은 그 코드에 다른 길로 닿을 때를 막으려고 그대로 둔다.
- `check-image.py`는 오버레이의 값이 거짓이 아니거나 없는 이미지, 위 코드가 남은 이미지를 거부한다. 두 빌드의 실제 `Settings.apk`에 편집을 적용해 여섯 메서드가 모두 바뀌고 두 번째 적용에서는 바뀌는 것이 없음을 보았다.

### 확인하지 못한 것
- 기기. 이미지를 만들거나 실행하지 않았다. 고친 메서드를 ART가 받아들이는지는 이미지 빌드의 dex2oat(`--abort-on-hard-verifier-error`)가 처음 본다.
- 감사는 소스로만 했고 모든 화면을 컨트롤러마다 따라가지는 않았다. 따라가지 않은 곳: 네트워크의 SIM과 인터넷 화면, 앱, 알림, 배터리, 저장소, 위치, 계정, 보안의 생체 인식 컨트롤러, NFC와 UWB와 Thread 컨트롤러, 진동, 날짜와 시간, 초기화 옵션, 블루투스 밖의 개발자 옵션. Android 16은 긴급, 밝기, 제공자 호출 목록만 17과 맞춰 보았다.
- 안전 및 긴급 상황 화면에 남는 "무선 긴급 경보" 줄(`app_and_notif_cell_broadcast_settings`)은 셀 브로드캐스트 모듈의 설정을 이름으로 연다. 그 모듈이 이미지에 있는지, 눌렀을 때 열리는지는 기기에서 본다.
- 최상위 "안전 및 긴급 상황" 줄 자체를 숨기려면 `config_show_emergency_settings`를 거짓으로 두면 된다. 화면에 남는 것이 있어 이번에는 바꾸지 않았다. 숨길지는 소유자가 정한다.

### 밝기 줄 숨기기 (2026-11-15)
소유자는 디스플레이 화면의 "밝기 수준" 줄을 아예 보이지 않게 하기로 했다. PC에서 화면 밝기는 호스트(Windows, macOS, Linux)의 것이다. 같은 화면에 있는 다른 밝기 줄도 갈 곳이 없으면 함께 숨긴다. 기기는 만지지 않았다. 소스는 위와 같은 고정 커밋과 cuttlefish(`device/google/cuttlefish`, 16은 `4d368849`, 17은 `283645aa`)에서 `.scratch/settings-brightness/fetch.py`로 받았고, 두 빌드의 실제 `Settings.apk`와 `framework-res.apk`를 읽었다.

찾은 것:
- 디스플레이 화면(`DisplaySettings`, `res/xml/display_settings.xml`)의 첫 범주 `category_brightness`("밝기")에는 줄이 셋 있다. "밝기 수준"(`RestrictedPreference`, 키가 문자열 리소스라 XML에 글자 키가 없다), "자동 밝기"(`AutoBrightnessPreferenceController`), "HDR 밝기"(`HdrBrightnessPreferenceController`). 16과 17의 이 범주는 같다.
- 두 빌드 모두 이 화면을 코드로도 만든다. `DisplayScreen.isFlagEnabled`가 두 빌드의 dex에서 상수 참이다(`catalystDisplaySettingsScreen`). `hasCompleteHierarchy()`가 거짓이라 "하이브리드"다. Settings는 XML을 부풀리고, `PreferenceScreenBindingHelper.bindRecursively`(17 379-427행)가 코드의 메타데이터를 XML에 있는 키에만 붙인다. XML에 없는 키는 위젯을 만들지 않고 "Metadata not bound"만 남긴다(`PreferenceBindingPlaceholder`만 예외). 계층에 있는 키의 컨트롤러는 `DashboardFragment.removeControllersForHybridMode`(16 412-432행)가 뺀다.
- 그래서 "밝기 수준" 줄을 실제로 그리는 것은 두 빌드 모두 `BrightnessLevelPreference`(메타데이터)다. 표시 여부는 `PreferenceBinding.bind`의 `isVisible = isAvailable(context) != false`(16 103행, 17 112행)가 정한다. 17의 `isAvailable`은 `display.isInternal`이면 참이고(`BrightnessLevelExtensions.kt`), 16의 `BrightnessLevelPreference`는 `PreferenceAvailabilityProvider`가 아니어서 늘 보인다. XML 컨트롤러 `BrightnessLevelPreferenceController.getAvailabilityStatus`도 16은 `AVAILABLE` 상수, 17은 같은 `isInternal`이다. 이 줄을 끄는 리소스(설정 값)는 어느 빌드에도 없다.
- "자동 밝기"는 프레임워크 값 `config_automatic_brightness_available`이 정한다(16 컨트롤러, 17 `AutoBrightnessExtensions.kt`). framework-res의 값은 거짓이지만 cuttlefish의 오버레이(`shared/overlays/core/res/values/config.xml:22`)가 참으로 둔다. 그래서 이 줄은 보였다. 17은 `catalystScreenBrightnessMode`가 상수 참이라 `AutoBrightnessScreen`이, 16은 상수 거짓이라 XML 컨트롤러가 그린다. 이 기능은 빛 센서 값으로 Android의 밝기 수준을 정한다. 게스트에는 호스트가 가진 빛 센서가 전달될 수 있지만(`dsa-sensors`), 게스트 디스플레이는 Android에 밝기 조절을 알리지 않고 호스트에 밝기를 넘기지도 않는다. 켜도 화면에 보이는 것은 없다.
- "HDR 밝기"는 디스플레이가 HDR이고 HDR/SDR 비율을 알릴 때만 보인다(`HdrBrightnessUtils`). 태스크의 디스플레이는 HDR을 알리지 않으므로 지금도 보이지 않는다.
- 범주는 안의 줄이 모두 숨어도 제목을 그린다. 줄마다 사용 가능 여부로 숨기면 "밝기" 제목만 빈 채로 남는다.

고친 것:
- `Settings.apk`의 컴파일된 `display_settings.xml`에서 `category_brightness` 범주를 안의 세 줄과 함께 뺀다(`SETTINGS_PREFERENCES_WITHOUT_BRIGHTNESS`, `remove_xml_elements`로 키를 찾는다). 하이브리드 화면은 XML에 있는 것만 그리므로 코드의 밝기 메타데이터도 함께 사라진다. XML에서 만들던 자동 밝기와 HDR 컨트롤러는 만들어지지 않고, `DisplaySettings`가 코드에서 만드는 `BrightnessLevelPreferenceController`는 하이브리드에서는 빠지고 XML만 쓰는 경우에도 보일 줄을 찾지 못한다. Settings의 검색 색인도 이 XML을 읽으므로 세 줄을 싣지 않는다.
- 프레임워크 오버레이가 `config_automatic_brightness_available`을 거짓으로 둔다(`FRAMEWORK_OVERLAY_BOOLEANS`). 기기에 자동 밝기가 없다는 참인 답이다. 디스플레이 전원 컨트롤러는 자동 밝기 컨트롤러를 만들지 않아 그 일로 빛 센서를 듣지 않고, 검색이나 인텐트로 열리는 자동 밝기 화면(`AutoBrightnessSettings`)의 스위치도 사용할 수 없음이 되어 검색에서 빠진다.
- `check-image.py`는 디스플레이 화면에 범주가 남았거나 `display_settings.xml`이 없는 Settings(`settings_brightness_problems`), 그리고 그 값이 참이거나 없는 프레임워크 오버레이(`adaptive_brightness_overlay_problems`)를 거부한다.
- 두 빌드(15581820, 16373615)의 실제 `Settings.apk`에 모든 Settings 편집을 적용해 보았다(`.scratch/settings-brightness/verify_brightness.py`). 두 빌드 모두 범주가 빠지고(요소 30개에서 26개), 범주 밖의 요소와 속성은 전과 같게 읽히며, 두 번째 적용에서는 바뀌는 것이 없다. #804의 dex 편집과 #811의 하단 여백 편집도 함께 모두 적용되어 남은 것이 없다. 프레임워크 오버레이가 바꾸는 이름은 두 빌드의 framework-res에 모두 있다.

확인하지 못한 것:
- 기기. 이미지를 만들거나 실행하지 않았다. 디스플레이 화면이 다음 범주(`category_lock_display`)부터 그려지는지, 하이브리드 바인딩이 경고만 남기고 끝나는지는 이미지에서 처음 본다.
- 프레임워크 오버레이의 거짓이 cuttlefish의 참을 이기는지. cuttlefish의 값은 framework-res에 들어 있지 않으므로 런타임 오버레이로 온다. DSA 오버레이의 우선순위는 100이다. 기기에서 `cmd overlay lookup`으로 본다.
- HDR 밝기 줄도 범주와 함께 빠진다. 지금은 보이지 않는 줄이지만, 호스트가 HDR 디스플레이를 게스트에 알리게 되면 다시 생각한다.

## R50. 설정 하위 화면의 아래 여백: 첫 화면에 있는 16 dp가 하위 화면에는 없었다 (FR-22)

**기준.** 2026-11-15 소유자가 PC(Android 17 `16373615`)에서 알린 것은 설정의 하위 화면에 첫 화면이 가진 아래 여백이 없다는 것이다. 이 절의 첫 판(PR #804)은 그 보고를 거꾸로 읽어 "하위 화면 아래에 빈 띠가 남는다"로 적고 띠를 만드는 곳을 찾았다. 그런 곳은 없었고, 없는 것이 바로 문제였다. 같은 날 소유자 PC에서 잰 값은 이렇다. 하위 화면 "접근성"(`com.android.settings/.SubSettings`), 창 1096x1142 px, 262 dpi, 목록을 끝까지 내린 상태에서 `content_frame`과 `recycler_view`가 창 아래 끝까지 닿고, 마지막 카드("텍스트 음성 변환 출력")의 둥근 아래 모서리가 창 끝에 붙는다. 첫 화면은 #760(아래 인셋 0)과 #767(Android의 프리폼 패딩 16 dp 유지) 뒤로 목록 끝에 16 dp가 남는다. 이번에도 기기는 만지지 않았다. 소스와 두 빌드의 실제 APK만 읽었다.

### 확인한 자료와 방법
- R49와 같은 고정 커밋의 Settings와 SettingsLib 소스(16과 17). `.scratch/subpage-padding/fetch.py`로 받았다.
- 두 빌드(15581820, 16373615)의 실제 `Settings.apk`와 `PermissionController.apk`, Android 16의 `SettingsIntelligence.apk`. `Settings.apk`는 target_files의 것과 크기와 CRC가 같음을 확인했다.
- 모든 컴파일된 레이아웃에서 스크롤하는 뷰와 그 `paddingBottom`, `clipToPadding`을 뽑았다(`.scratch/subpage-padding/probe.py`). 아래 여백을 읽거나 목록의 패딩을 정하는 메서드는 dex를 풀어 읽었다(`dis.py`).
- 고친 것은 두 빌드의 실제 APK에 적용해 보았다(`verify.py`, `write_edited.py`).

### 찾은 것
- 하위 화면이 아래에 두는 것은 하나다. `SettingsBaseActivity.onCreate`가 부르는 `Utils.setupEdgeToEdge`(17 `Utils.java:1535-1552`)가 `android.R.id.content`를 `getInsets(systemBars() | ime() | displayCutout())`의 `bottom`만큼 채운다. 태스크에는 내비게이션 바 소스가 없고(#760), 게스트의 입력기는 창을 띄우지 않으며, 컷아웃도 없으므로 이 값은 0이다. 폰에서는 이 값이 목록 아래의 공간이 된다.
- 16 dp는 첫 화면에만 있다. Android 17의 `TopLevelSettings.setPaddingHorizontal`(263-274행)이 `isRunningInFreeformWindow`일 때 목록의 아래 패딩을 `dashboard_padding_bottom`(16 dp)으로 둔다. 하위 화면에는 프리폼이나 캡션 바를 보고 여백을 더하는 코드가 없다. Android 16의 첫 화면에는 그 코드도 없다. `onCreateRecyclerView`가 `setPadding(mPaddingHorizontal, 0, mPaddingHorizontal, 0)`을 부르고, 그 빌드의 dex에서 `setPaddingHorizontal`을 부르는 곳은 없다. 곧 Android 16은 첫 화면도 창 끝에 붙는다.
- 하위 화면의 종류와 각각이 아래 공간을 얻는 곳:
  - 환경설정 화면(대부분): androidx.preference가 `PreferenceFragmentCompat`마다 `preference_recyclerview.xml`을 부풀린다. 컴파일된 레이아웃은 `paddingBottom` 0 dp에 `clipToPadding` 거짓이다. Settings에서 `onCreateRecyclerView`를 재정의하는 프래그먼트는 모두 먼저 super를 부른다(설정 마법사용 Glif 레이아웃만 예외다). 탭이 있는 화면(`ProfileSelectFragment`)도 탭마다 이 목록이다.
  - Compose 화면(앱 목록, 앱 정보, 특별한 앱 접근 등, `SpaActivity`): SettingsLib의 스캐폴드 둘이 Material `Scaffold`의 `contentWindowInsets = WindowInsets.safeDrawing`에서 나온 아래 패딩을 화면에 넘긴다. `SettingsScaffold`는 `VerticalPaddingValues`로 감싸 넘기고 `RegularScaffold`가 열 끝의 `Spacer` 높이로 쓴다. `SearchScaffold`는 `paddingValues.calculateBottomPadding()`을 그대로 넘기고 `AppList`가 `LazyColumn`의 `contentPadding`으로 쓴다. 둘 다 스크롤되는 여백이다. `ManageApplications`는 목록 종류에 Compose 화면이 있으면 그리로 넘어간다(`getSpaDestination`).
  - 자기 목록을 가진 화면: Compose로 넘어가지 않는 앱 목록(`manage_applications_apps.xml`, `RecyclerView`, `clipToPadding` 거짓, 패딩 없음), 개발자 옵션의 실행 중인 서비스(`running_processes_view.xml`, `ListView`)와 서비스 상세(`running_service_details.xml`, `NestedScrollView`, `clipToPadding` 거짓), 신뢰할 수 있는 자격 증명(`trusted_credential_list_container.xml`, `ListView`).
  - 검색 결과: Android 16은 별도 앱 SettingsIntelligence의 `search_panel.xml`이고 목록(`list_results`)이 제 `dashboard_padding_bottom`을 아래 패딩으로 이미 가진다. Android 17 빌드에는 이 앱이 없다.
  - 아래에 단추를 고정한 화면: 초기화(`main_clear.xml`)와 잠금 설정 같은 Glif 레이아웃, 기기 관리자 추가(`device_admin_add.xml`). 스크롤 영역이 단추 막대 위에서 끝나고 단추는 제 여백을 가진다. `settings_main_prefs.xml`의 단추 막대는 설정 마법사가 띄울 때만 보인다.
  - 권한 화면(권한 관리자, 앱의 권한): PermissionController의 화면이고 같은 `preference_recyclerview.xml`(0 dp)을 쓴다.
- 폰에서 이 자리는 스크롤되는 여백이 아니라 고정된 띠다. `setupEdgeToEdge`가 콘텐츠 뷰 자체를 채우기 때문이다. 같은 곳에 16 dp를 더하면 스크롤하는 동안 목록이 창 끝 16 dp 위에서 잘린다. 그래서 그 자리가 아니라 스크롤하는 뷰 안에 둔다.

### 고친 것
모든 하위 화면이 목록을 끝까지 내렸을 때 마지막 항목과 창 아래 끝 사이에 첫 화면과 같은 16 dp(`SETTINGS_LIST_END_DP`)를 둔다. 스크롤하는 뷰의 패딩이고 그 뷰는 패딩에서 자르지 않으므로, 스크롤하는 동안 항목은 창 끝까지 그려진다. 전부 `make-image.py`가 `Settings.apk` 안에서 한다.
- 컴파일된 레이아웃(`SETTINGS_LIST_END`): `preference_recyclerview.xml`의 `paddingBottom`을 16 dp로 바꾸고, `manage_applications_apps.xml`의 목록과 `running_service_details.xml`의 스크롤 뷰에 `paddingBottom` 16 dp를 더하고, 두 `ListView` 레이아웃에는 `paddingBottom` 16 dp와 `clipToPadding` 거짓을 더한다. 속성 이름이 파일에 없으면 문자열 풀과 리소스 맵에 이름을 넣고 뒤의 문자열 번호를 민다(`add_xml_attribute_name`).
- Compose(`SETTINGS_CODE_LIST_END`): `VerticalPaddingValues.calculateBottomPadding`과 `SearchScaffoldKt`의 람다에서 `PaddingValues.calculateBottomPadding` 호출과 그 `move-result`를 `const/high16`(16.0f)으로 바꾼다. 메서드 크기를 지켜야 하는 dex 편집에는 "인셋 + 16"을 넣을 자리가 없어(7 코드 단위짜리 메서드에 3 단위가 더 든다) 상수로 둔다. 태스크의 아래 인셋은 어느 종류든 0이므로 결과는 같다. 람다의 이름은 빌드마다 다르므로(16은 `SearchScaffold$lambda$12`, 17은 `$r8$lambda$...`) 그 클래스에서 이 호출을 가진 메서드를 모두 고친다.
- Android 16 첫 화면: `onCreateRecyclerView`의 `setPadding` 호출을 건너뛴다. 레이아웃의 16 dp가 남아 Android 17 첫 화면과 같아진다. Android 17의 첫 화면은 제 코드가 16 dp를 다시 정하므로 그대로다. 두 창 배치의 왼쪽 창(첫 화면)과 오른쪽 창(하위 화면)도 같은 코드와 레이아웃이라 따로 다루지 않았다.
- PermissionController: 같은 레이아웃의 `paddingBottom`을 16 dp로 바꾼다(권한 APEX 안의 APK, 카드 모서리를 고치는 같은 길).
- `check-image.py`는 이 레이아웃이나 스캐폴드 코드가 아예 없는 Settings, 그리고 고쳐지지 않은 Settings를 거부한다(`settings_list_end_problems`).
- 두 빌드의 실제 APK에 적용해 보았다. Android 16은 여덟 곳(레이아웃 다섯, 메서드 셋), Android 17은 일곱 곳(첫 화면 메서드는 고칠 것이 없다)이 바뀌고, 두 번째 적용에서는 바뀌는 것이 없다. 바뀐 레이아웃은 더한 속성 말고는 모든 요소와 속성이 전과 같게 읽힌다. PermissionController도 두 빌드에서 같다.
- 고치지 않은 것과 그 까닭: 검색 결과는 제 패딩이 있다. 단추를 아래에 고정한 화면은 스크롤 영역이 단추 위에서 끝나고 단추가 제 여백을 가지므로 그대로 둔다. Files(DocumentsUI)는 설정 화면이 아니다.

### 큰 제목(FR-33)과의 관계
높이 600 dp 이상인 창에서는 하위 화면이 큰 제목을 펼쳐 연다. 그때 `content_frame`은 창 높이에서 접힌 툴바만 뺀 높이라 아래 123 dp(179 dp - 56 dp)가 창 밖에 있고, 스크롤하면 제목이 먼저 접힌 뒤 목록이 움직인다. 16 dp는 목록 안의 패딩이므로 이 순서를 바꾸지 않는다. 제목이 접히면 목록의 아래 끝이 창 끝에 오고, 목록을 끝까지 내리면 마지막 항목이 그 16 dp 위에 선다. 목록이 창 높이와 비슷해 스스로 스크롤하지 않는 화면은 제목이 접힌 뒤 마지막 항목 아래에 16 dp보다 많이 남을 수 있다. 이것은 Android의 큰 제목 동작 그대로다.

### Image test
`dsa/host/platform/linux/tests/system_screens.rs`는 디스플레이 화면의 목록이 창 아래 끝에 닿는지만 보았다(#804). 이제 목록을 끝까지 내린 뒤에도 목록이 창 끝에 닿고(띠가 아니다), 마지막 행이 그 끝에서 16 dp 위에 있는지 본다(0도 아니고 띠도 아니다). 목록이 스크롤하지 않을 만큼 짧으면 16 dp 이상인지만 본다.

### 확인하지 못한 것
- 기기. 이미지를 만들거나 실행하지 않았다. 고친 메서드를 ART가 받아들이는지는 이미지 빌드의 dex2oat(`--abort-on-hard-verifier-error`)가, 고친 레이아웃이 부풀려지는지는 Image test와 소유자 PC에서 처음 본다.
- `system_screens.rs`는 리눅스에서만 빌드되므로 고친 검사를 여기서 컴파일하지 못했다.
- Compose 화면의 16 dp는 소스와 dex로만 확인했다. 앱 목록, 앱 정보, 특별한 앱 접근 화면을 PC에서 끝까지 내려 본다.
- 자기 레이아웃을 가진 화면은 APK의 레이아웃을 훑어 골랐다. 드물게 열리는 화면 가운데 스크롤하는 뷰가 창 끝까지 닿는데 위 목록에 없는 것이 남아 있을 수 있다(언어 순서 목록 `locale_order_list.xml`은 목록이 화면보다 길 때만 해당한다).
- 창 높이가 큰 제목을 펼치는 화면에서, 아래에 단추를 고정해 둔 화면의 단추가 창 밖 123 dp 안에 놓일 수 있다는 것은 여전히 기기에서 보아야 한다(SettingsLib은 이 테마에서 제목을 끌어 접지 못하게 한다).

## R51. 높이가 고정된 앱 바가 위쪽 인셋에 눌리는 까닭, 그리고 밝은 띠 위의 밝은 글리프 (FR-22)

**기준.** 2026-11-15 소유자 PC(Android 17 이미지, 200% 모니터, 게스트 262 dpi)의 MX Player 3.4.3(`com.mxtech.videoplayer.ad`, targetSdk 36), 창 1439x1166 px, 구성 `sw712dp w879dp h712dp land`. 소유자가 준 `dumpsys` 출력과 코드만 읽었다. 기기와 바탕 화면은 건드리지 않았고 APK는 열어 보지 않았다. 프레임워크 소스는 `android-16.0.0_r1`과 `android-17.0.0_r1` 태그의 `DesktopModeWindowDecoration.java`, `DecorView.java`, `InsetsSource.java`를, AndroidX는 `androidx-main`의 `appcompat/widget/Toolbar.java`를 `.scratch/caption-compat`에 받아 읽었다.

### A. 설정 화면의 앱 바가 눌린다

본 것.

- 창은 `statusBars`와 `captionBar` 소스를 같은 프레임(높이 58 px, 플래그 없음)으로 받는다. 에이전트가 주는 그대로다(`AndroidTaskActions.setCaptionInset`, `addInsetsSource`의 flags 0). 프레임워크 리소스 `status_bar_height`도 262 dpi에서 35.4198 dp, 곧 58 px다(`make-image.py`의 `status_bar_overlay_files`, `test_fr22_the_status_bar_height_is_the_title_bars_at_each_density`). 인셋과 리소스가 어긋나지 않는다.
- 첫 화면: `Toolbar 0,0-1439,150`, 자식은 y=58부터. 인셋 58 px에 바 92 px(56 dp)가 더해졌다. 높이가 내용에 맞춰 늘어나는 바다.
- 설정 화면(`ActivityPreferences`): `Toolbar 0,0-1439,105`, 뒤로 단추 `0,87-92,134`, 제목 `131,64-191,99`. 바 전체가 105 px(64 dp, sw600dp의 `actionBarSize`)이고 그 안에서 위 58 px이 패딩이다.

원인. 이 숫자는 높이가 `?attr/actionBarSize`로 고정되고 `minHeight`도 같은 값인 AndroidX `Toolbar`에 위쪽 패딩 58 px이 더해졌을 때 그대로 나온다.

- 단추의 높이 47 px: `Toolbar.onMeasure`는 내비게이션 단추를 부모의 높이 한도에서 패딩을 뺀 만큼으로 잰다(`Toolbar.java:1834`, `measureChildConstrained`). 105 - 58 = 47.
- 단추의 위치 87 px: 단추의 세로 정렬은 기본이 `Gravity.TOP`이고(`:276`), `getChildTop`은 그때 `getPaddingTop() - (childHeight - alignmentHeight) / 2`를 돌려준다(`:2218`, `:2221`). `alignmentHeight`는 `min(minHeight, 높이)` = 105(`:1968`). 58 - (47 - 105) / 2 = 87. 관찰한 값과 같다. 단추는 87..134에 놓이고 바는 105에서 끝나므로 아래 29 px이 잘린다.
- 제목 `64..99`는 남은 47 px의 가운데다.

곧 앱이 높이를 고정한 바에 위쪽 인셋을 패딩으로 준 것이다(`fitsSystemWindows`이거나 앱의 인셋 코드, 어느 쪽인지는 APK를 봐야 안다). DSA가 준 값 때문에 생긴 모순이 아니다. 같은 레이아웃은 폰에서도 같은 꼴로 눌린다. 56 dp 바에 24 dp 상태 표시줄이면 32 dp가 남고 단추는 36..68 dp에 놓여 12 dp가 잘린다. 카메라 구멍이 있는 폰의 상태 표시줄은 24 dp보다 높아 더 눌린다. DSA의 35.4 dp는 그 범위 안이지만 24 dp보다 크므로 더 눈에 띈다. `mIsInMultiWindowMode`와 sw600dp 구성은 바를 64 dp로 키울 뿐 원인이 아니다.

Android 데스크톱 창이 하는 일. `DesktopModeWindowDecoration.updateRelayoutParams`는 제목 표시줄을 직접 그리겠다고 하지 않은 앱의 캡션 소스에 `FLAG_FORCE_CONSUMING_OPAQUE_CAPTION_BAR`를 붙인다(Android 16 `:1041`-`:1047`은 플래그 `ENABLE_CAPTION_COMPAT_INSET_FORCE_CONSUMPTION_ALWAYS` 아래, Android 17 `:1180`-`:1185`는 늘). 주석은 "including non-immersive apps that just don't handle caption insets properly"다. `DecorView.updateColorViews`는 그 플래그가 있고 앱이 `APPEARANCE_TRANSPARENT_CAPTION_BAR_BACKGROUND`를 켜지 않았으면 캡션 바 인셋을 소비해 내용 루트의 위 여백으로 만든다(Android 16 `:1240`-`:1263`, Android 17 `:1173`-`:1194`). 앱은 캡션 아래에서 시작하고 위쪽 인셋 0을 받는다. 상태 표시줄 소스는 프리폼 창에 주지 않는다(R30). 띠는 셸이 불투명하게 칠한다.

선택지. 어느 것도 구현하지 않았다. 2와 3은 SPEC FR-22가 약속한 것을 바꾸므로 소유자의 결정이다.

1. 그대로 둔다. 인셋을 스스로 다루는 앱(YouTube, MX의 첫 화면)은 앱 바 색이 띠까지 이어진다. 높이를 고정하고 패딩을 주는 화면은 폰에서처럼 눌린다. 비용 없음.
2. 모든 앱에 Android 데스크톱의 방식: 캡션 바 소스에 `FLAG_FORCE_CONSUMING_OPAQUE_CAPTION_BAR`를 주고 상태 표시줄 소스를 주지 않는다. 눌리는 화면이 모두 고쳐진다. 대신 모든 앱이 띠 아래에서 시작하고, 띠에는 앱 바가 아니라 창 배경이 보인다. 호스트가 띠 아래의 색으로 띠를 채워야 통합된 모양이 남는데(지금의 채우기는 띠가 비거나 검을 때만 한다), 위쪽이 그림이나 그라데이션인 앱은 띠가 한 색 막대로 끊긴다. FR-22의 "앱 화면이 그 아래까지 이어진다"를 버리는 일이다.
3. 앱별 호환 스위치(앱의 창 설정, 기본은 꺼짐): 켠 앱의 태스크에만 2의 인셋을 준다. 기본 모양은 그대로고, 눌리는 앱만 사용자가 고친다. 비용: 새 설정과 새 요구 사항, 에이전트가 태스크마다 소스의 꼴을 바꾸는 코드, 호스트의 띠 채우기를 "띠가 창 배경색일 때"까지 넓히는 일. Android 자신도 앱별 호환 정책(`shouldExcludeCaptionFromAppBounds`)을 둔다.
4. 상태 표시줄 인셋을 폰의 24 dp로 줄이고 나머지를 소비시킨다. 고치지 못한다. 고정 높이 바는 패딩이 얼마든 `alignmentHeight` 때문에 단추가 패딩의 절반만큼 내려가 잘린다(24 dp면 12 dp). 띠의 위쪽에는 창 배경이 보여 모양도 깨진다.

추천은 3이다. 대부분의 앱은 Android 15부터의 edge-to-edge 강제 때문에 상태 표시줄 인셋을 이미 다루고, 통합된 띠는 그런 앱에서만 얻는다. 2는 드문 앱을 위해 모든 앱의 모양을 내준다.

### B. 밝은 띠 위에 밝은 글리프가 그려진다

원인. 표본을 늦게 뜨거나 한 번만 떠서가 아니다. 띠의 표본은 프레임이 올 때마다(최대 200 ms에 한 번) 다시 뜬다. 앱이 `APPEARANCE_LIGHT_STATUS_BARS`를 켜지 않으면 에이전트는 그 태스크를 어두운 상태 표시줄로 알리고(`SystemBarAppearances`, 폰에서 플래그가 꺼져 있으면 밝은 아이콘이다, PR #748), 호스트의 `shown_tone`은 앱이 말한 것이 있으면 픽셀을 보지 않고 그대로 따랐다(PR #723). 179 기준은 앱이 아무 말도 하지 않은 창에만 쓰였다. 설정 화면은 플래그를 켜지 않은 채 밝은 회색 바(#E0E0E0쯤, 상대 휘도 0.745)를 띠 뒤까지 그리므로 흰 글리프가 그 위에 놓였다(대비 1.3 대 1). 폰에서도 이 화면의 상태 표시줄 아이콘은 흰색일 것이다.

고친 것(`dsa/host/core/src/compositor/caption.rs`).

- 표본에 띠의 가장 어두운 곳과 가장 밝은 곳의 휘도(`BandSample.range`)를 더했다. 앱이 말한 색조는 시작 값이고, 띠 전체에서 읽을 수 없을 때만 물러난다(`readable_tone`). 밝은 글리프는 띠의 가장 어두운 곳조차 휘도 0.5를 넘으면(흰색의 대비가 어디서나 2 대 1 아래) 어두워지고, 띠의 어딘가가 0.4 아래로 내려가면 돌아온다. 어두운 글리프는 가장 밝은 곳조차 0.05 아래면 밝아지고 0.08을 넘으면 돌아온다. 그 사이에서는 그려진 색조를 지키므로 깜빡이지 않는다.
- 밝고 어두운 곳이 섞인 띠(FLO의 앨범 그림 위 어두운 그라데이션, 사진 머리글)는 어느 한 곳에서는 앱의 색조가 읽히므로 앱의 말이 그대로 선다. PR #723이 고친 경우는 그대로다.
- Windows 호스트는 프레임이 멎은 뒤 마지막 프레임의 띠를 한 번 더 읽는다(`WindowPresenter::settle_band`, `band_reading_owed`). 표본은 200 ms에 한 번만 복사하고 다음 프레임이 올 때 읽으므로, 화면 전환의 마지막 프레임은 읽히지 않고 전환 도중의 색이 남을 수 있었다.

SPEC의 수용 기준 "밝은 상태 표시줄을 쓰는 앱의 창은 어두운 글리프를, 어두운 상태 표시줄을 쓰는 앱의 창은 밝은 글리프를"은 그대로 지켜진다. 앱의 바가 실제로 그 밝기일 때는 결과가 같고, 바가 끝에서 끝까지 반대 밝기일 때만 달라진다.

### 확인하지 못한 것

- MX Player의 레이아웃 자체. `toolbar_activity_layout`의 `layout_height`와 `fitsSystemWindows`는 APK를 풀어야 보인다. 같은 화면을 Android 16 폰이나 에뮬레이터에서 열어 눌리는지 보면 앱의 문제인지 바로 갈린다.
- 실기에서의 B. 테스트는 가짜 표본으로 한 것이다. 설정 화면에서 글리프가 어두워지는지, 첫 화면으로 돌아가면 다시 밝아지는지, FLO 플레이어 화면이 흰 글리프를 지키는지 PC에서 본다.
- 리눅스 호스트의 GPU 경로가 마지막 프레임의 띠를 읽는지는 보지 않았다.

### C. 선택지 3을 만들며 읽은 것 (2026-11-15 소유자 결정)

**결정.** 소유자가 A의 선택지 3을 골랐다. 앱별 스위치 "제목 표시줄 아래에서 시작"이고 기본은 꺼짐이다(SPEC FR-22, FR-30).

**기준과 방법.** `android-16.0.0_r1`과 `android-17.0.0_r1` 태그의 `DecorView.java`, `DesktopModeWindowDecoration.java`, `android-16.0.0_r1`의 `InsetsSource.java`와 `DesktopModeFlags.java`를 android.googlesource.com에서 읽었다. 줄 번호가 없는 페이지라 식별자로 적는다. 빌드하거나 기기에서 돌려 보지 않았다.

**읽은 것.**

- `InsetsSource`: `FLAG_FORCE_CONSUMING = 1 << 2`, `FLAG_FORCE_CONSUMING_OPAQUE_CAPTION_BAR = 1 << 4`. 뒤의 것은 캡션 바를 보이게 요청한 창에서도 인셋을 소비시키고, 창이 `APPEARANCE_TRANSPARENT_CAPTION_BAR_BACKGROUND`를 쓰면 효과가 없다고 주석에 적혀 있다.
- `DesktopModeWindowDecoration.updateRelayoutParams`: 투명한 캡션을 요청하지 않은 앱 머리글의 캡션 소스에 `FLAG_FORCE_CONSUMING`(`shouldExcludeCaptionFromAppBounds`가 아닐 때)과 `FLAG_FORCE_CONSUMING_OPAQUE_CAPTION_BAR`를 붙인다. Android 16에서는 뒤의 것이 `ENABLE_CAPTION_COMPAT_INSET_FORCE_CONSUMPTION_ALWAYS.isTrue()` 아래에 있고, Android 17에서는 조건이 없다.
- `DecorView.updateColorViews`(Android 17): `isOpaqueCaptionBar = customizableWindowHeaders() && (appearance & APPEARANCE_TRANSPARENT_CAPTION_BAR_BACKGROUND) == 0`, `consumingOpaqueCaptionBar = mLastForceConsumingOpaqueCaptionBar && isOpaqueCaptionBar`. 참이면 `consumingTypes |= captionBar()`가 되고, `consumedInsets = mLastInsets.getInsets(consumingTypes)`가 내용 루트의 `lp.topMargin`이 되며, 앱에는 `insets.inset(consumedInsets)`가 간다. 앱은 띠 아래에서 시작하고 위쪽 인셋 0을 받는다.
- `DecorView.updateColorViews`(Android 16): 같은 식 앞에 `ENABLE_CAPTION_COMPAT_INSET_FORCE_CONSUMPTION_ALWAYS.isTrue() &&`가 붙는다. 이 검사는 앱 프로세스에서 돈다. `DesktopModeFlags.isTrue()`는 개발자 옵션 재정의가 없으면 aconfig 플래그 `enableCaptionCompatInsetForceConsumptionAlways`의 값을 돌려준다.
- 띠의 그림: 상태 표시줄 색 뷰는 `calculateStatusBarColor(appearance)`(창의 `mStatusBarColor`)로, 높이 `mLastTopInset`만큼 그려진다. 캡션을 소비해도 이 호출에는 캡션에 따른 분기가 없다. 그래서 게스트가 합성한 프레임의 띠 자리에는 앱의 상태 표시줄 색이, 그 색이 투명하면 장식 뷰의 창 배경이 보인다.

**만든 것.**

- 게스트: 호스트가 켠 앱의 패키지 목록을 보낸다(`CaptionCompat`). 에이전트는 태스크를 처음 볼 때 그 목록으로 방식을 정하고, 그 태스크에 상태 표시줄 소스를 주지 않으며 캡션 바 소스에 두 플래그를 준다(`AndroidTaskActions.setCaptionInset`의 `opaque`). 호스트가 띠 높이를 말하기 전의 예상 띠도 같은 꼴이다. 목록은 게스트 데몬이 붙자마자 오는데 에이전트는 그 뒤에 뜨므로, 데몬(`dsa-channeld`)이 마지막 목록을 기억했다가 나중에 붙는 클라이언트에 준다.
- 투명한 캡션을 요청한 앱: 프레임워크가 인셋을 대신 소비하지 않는다(위의 `isOpaqueCaptionBar`). 그래서 캡션 바 인셋에 띠 전체를 덮는 경계 사각형 하나를 주어 띠에 빈 자리가 없다고 알리고, 호스트는 그 창을 앱이 그리는 제목 표시줄로 다루지 않는다.
- 호스트: 띠의 색은 프레임의 띠 픽셀에서 읽는다(`below_title_bar_sample`). 띠 표본에 "띠가 한 색일 때의 그 색"(`BandSample.band`)을 더했다. Windows와 Linux 호스트가 띠를 칠한다. macOS 호스트의 표준 창은 내용이 이미 제목 표시줄 아래에 있어 띠가 없다.
- 열려 있는 창에는 적용하지 않는다. 프레임워크는 인셋이 바뀌면 바로 다시 나눠 주지만, 인셋을 화면이 만들어질 때 한 번만 읽는 앱(R51 앞부분의 YouTube 첫 화면)은 그 값을 지켜 이중 여백이 남는다.

**확인하지 못한 것.**

- Android 16 이미지에서 aconfig 플래그 `com.android.window.flags.enable_caption_compat_inset_force_consumption_always`의 값. 꺼져 있으면 Android 16에서는 `DecorView`가 캡션 인셋을 소비하지 않는다. 그때 앱은 상태 표시줄 인셋 0과 캡션 바 인셋(띠 높이)을 받으므로, `statusBars()`만 보는 앱은 띠 밑으로 들어가고 `systemBars()`를 보는 앱은 지금처럼 스스로 비운다. PC에서 `aflags list`와 `dumpsys window`로 본다. 꺼져 있으면 이미지에서 그 플래그를 켜는 방법을 따로 정해야 한다.
- `customizableWindowHeaders()` 플래그의 값. 꺼져 있으면 두 판 모두 소비가 일어나지 않는다. 에이전트가 이미 읽는 `APPEARANCE_TRANSPARENT_CAPTION_BAR_BACKGROUND`가 이 API와 함께 들어왔으므로 켜져 있다고 보았다.
- 프레임워크 리소스 `status_bar_height`를 직접 읽어 여백을 주는 앱. 리소스는 띠 높이 그대로이므로 그런 앱은 스위치를 켜도 여백을 한 번 더 준다.
- 실기의 띠 색. 가짜 표본으로만 시험했다.

### D. #805를 깐 뒤에도 MX 설정 화면의 글리프가 밝았던 까닭 (2026-11-15)

**기준.** 소유자 PC의 개발 빌드 0.2.4-dev.23(#805 포함), Windows 11. 설정 화면이 멈춘 뒤 몇 분이 지나도 이름, 뒤로 화살표, 캡션 단추가 밝은 회색 띠(#E0E0E0) 위에 밝게 그려졌다. 코드만 읽었다. 기기, 바탕 화면, 로그는 보지 않았다.

**읽은 것.**

- 결정 규칙은 맞다. 띠 전체가 #E0E0E0이면 표본은 가장 어두운 곳 745, 가장 밝은 곳 745이고 `readable_tone`은 어두운 글리프를 준다. 창(`CaptionWindow::retone`)은 이름, 뒤로 화살표, 단추를 모두 같은 `palette(shown)`으로 그린다. 앱의 말을 따로 쓰는 글리프는 없다. `pack_band_sample`도 값을 그대로 옮긴다.
- 합성된 태스크 프레임의 알파는 1이다. gfxstream `CompositorVk`는 대상을 `{0, 0, 0, 1}`로 지우고 미리 곱한 섞기만 쓰므로, 표본이 "불투명하지 않음"으로 읽힐 일은 없다.
- 그러므로 표본이 창에 닿지 않았다. 남는 길은 `WindowPresenter::probe_band`다. 띠의 복사는 프레임의 복사를 Flush하고 기다린 뒤에 기록되고, 그 뒤로 이 복사를 제출하는 것이 없다. 멈춘 창은 더 Present하지 않는다. 마지막 표본을 읽는 틱은 `Map(D3D11_MAP_FLAG_DO_NOT_WAIT)`만 부르며, 이 플래그는 명령 버퍼를 비우라는 요청이 아니다. 그래서 복사가 제출되지 않은 채 "아직 그리는 중"만 돌아오고, 글리프는 전환 도중 프레임(어두운 곳이 섞인 띠)의 색조를 지켰다고 본다. 세 번째 버퍼를 놓는 재 Present(2초 뒤)가 이것을 풀 수 있지만, 버퍼가 이미 둘이던 창(드문 프레임으로 바뀐 화면)에서는 그 일도 없다.
- 덧붙여 읽기가 다른 오류로 실패하면 복사를 버리고 다시 뜨지 않았다. 멈춘 창에서는 그 띠를 다시 읽지 않는다.

**고친 것.** 복사를 기록한 뒤 바로 `Flush`한다. 2초 넘게 읽히지 않으면 한 번 로그에 적고 다시 Flush한다. 읽기가 실패하면 한 번 적고 다음 틱에 다시 뜬다. 표본이 바뀔 때마다 한 줄("the title bar's band (58 rows of a 1439x1166 frame) reads ..."), 창의 색조가 바뀔 때마다 한 줄("the title bar's name, back arrow and buttons take dark glyphs: ...")을 적는다. 표본을 뜨는 자리(`band_points`)와 RGBA 프레임에서 뜨는 함수(`frame_band_sample`)를 core로 옮겨, 가짜 프레임으로 시험한다.

**확인하지 못한 것.** Flush가 원인이었는지는 PC의 로그로만 갈린다. 표본 줄이 나오지 않으면 표본이 아직 닿지 않는 것이고, 표본 줄의 값이 어두운 곳을 보이면 띠의 픽셀이 생각과 다른 것이다.

## R52. 앱 오버레이 창이 호스트에 보이지 않은 까닭과 창 하나씩으로 내보내는 길 (FR-39)

조사일 2026-11-15. 대상은 프레임워크 잠금(`dsa/guest/framework/framework-lock.json`)의 android16(`frameworks/base` `45034f06`, `frameworks/native` `fcbde2bc`)과 android17(`frameworks/base` `94b4c163`, `frameworks/native` `ae266dcb`), gfxstream `d047a572`다. 소스를 읽어 확인했고, 기기에서 확인해야 할 것은 맨 아래에 따로 적는다.

**증상.** FLO(`skplanet.musicmate`)의 떠 있는 가사는 `TYPE_APPLICATION_OVERLAY` 창으로 디스플레이 0에 생기고 표면도 있지만(`mHasSurface=true`), 어느 호스트 창에도 보이지 않았다. hwcomposer는 레이어를 태스크의 경계로 나누는데, 오버레이는 어느 태스크에도 속하지 않아 태스크 밖에 있으면 버려지고 태스크 안에 겹치면 그 태스크의 창에 그려졌다.

**창을 알아내는 길.**
- 창 관리자는 다른 앱의, 태스크에 속하지 않는 창을 어떤 앱에도 알려 주지 않는다. `DisplayAreaOrganizer`의 기능(`WindowedMagnification`, `HideDisplayCutout`, `OneHanded`, `AppZoomOut`)은 창 종류의 층을 통째로 묶어, 오버레이 하나를 떼어 주지 않는다. `SurfaceControl.mirrorSurface`는 대상의 핸들이 필요한데 얻을 길이 없다. `IWindowManager.mirrorDisplay`는 디스플레이 전체를 준다. 모두 창 하나의 표면을 주지 않으므로 쓰지 않는다.
- SurfaceFlinger는 표면이 있는 모든 창을 입력 디스패처를 위해 목록으로 낸다. `android.window.WindowInfosListener`(숨겨진 API)가 그 목록을 받고, 등록은 `ACCESS_SURFACE_FLINGER` 권한으로 된다(`SurfaceComposerAIDL::addWindowInfosListener`가 system, graphics uid와 이 권한을 받는다). 이 권한은 `signature` 보호 수준이라 플랫폼 서명인 에이전트가 받는다. 두 버전에서 클래스와 JNI가 같다.
- 목록의 `InputWindowHandle`에는 창 관리자가 넣은 `layoutParamsType`, `layoutParamsFlags`, `ownerUid`, `ownerPid`, `packageName`, `name`(정체 해시와 창 제목), `frame`, `surfaceInset`, `inputConfig`, `alpha`, 창 토큰이 SurfaceFlinger에서 올 때도 채워진다(`android_hardware_input_InputWindowHandle.cpp`의 `fromWindowInfo`). 배열은 앞에서 뒤 순서다. 기하가 바뀌면(`updateViewLayout`) 목록 전체가 다시 온다.
- `frame`은 표면 인셋을 뺀 창의 프레임이고(`LayerSnapshotBuilder`의 `getInputBounds`), 디스플레이의 물리 좌표다. 게스트 디스플레이는 돌지 않으므로 논리 좌표와 같다. hwcomposer가 보는 레이어의 프레임은 표면이므로, 에이전트가 `surfaceInset`을 더해 알린다.
- `FLAG_NOT_TOUCHABLE` 창도 목록에 나온다(`inputConfig`에 `NOT_TOUCHABLE`). 숨은 창은 `NOT_VISIBLE`로 남거나 목록에서 빠진다(`skip_invisible_windows_in_input` 플래그에 따라). 둘 다 숨은 것으로 다룬다.
- 리스너는 바인더 스레드에서 불리고, SurfaceFlinger는 리스너가 돌아올 때까지 다음 목록을 미룬다(`WindowInfosListenerInvoker`). 그래서 에이전트는 목록을 베껴 두기만 하고 바로 돌아간다.
- 함정: 입력 채널 없이 올린 창(`INPUT_FEATURE_NO_INPUT_CHANNEL`)은 `populateOverlayInputInfo`가 종류를 `TYPE_APPLICATION`으로, 토큰을 없이 채운다. 이런 창은 오버레이로 알아볼 수 없다. 일반 앱은 이 값을 쓸 수 없다(숨겨진 필드).
- 옛 종류(`TYPE_PHONE` 등)는 안드로이드 8 이상을 대상으로 하는 앱에서는 `INTERNAL_SYSTEM_WINDOW` 없이 거부된다(`PhoneWindowManager.checkAddPermission`). 다른 종류로 바뀌어 들어오는 것이 아니므로, 옛 앱이 올린 것만 그 종류 그대로 온다. 모든 오버레이 종류는 앱 창보다 위, 입력기보다 아래 층이다(`getWindowLayerFromTypeLw`).

**레이어를 내보내는 길.** composer3 HAL은 레이어마다 프레임, z, 버퍼, 합성 방식만 받는다. 이름과 창 종류는 오지 않는다(`LayerCommand.aidl`). 그래서 hwcomposer는 에이전트가 알린 프레임으로 레이어를 찾는다. 오버레이의 프레임과 정확히 같은 레이어가 그 표면이고, 앱이 옮기는 중이라 보고가 한 프레임 늦으면 같은 크기의 가장 가까운 레이어를 잡는다.

**투명도.** gfxstream의 `CompositorVk::compose`는 대상을 `{0, 0, 0, 1}`(불투명한 검정)로 지우고 레이어를 섞는다. 그래서 합성한 프레임의 알파는 언제나 1이고, 떠 있는 가사는 검은 상자에 담긴다. 지우는 색을 투명으로 바꾸면 프레임의 알파를 그대로 쓰는 호스트의 태스크 창이 비칠 수 있어 바꾸지 않았다. 대신 오버레이가 8비트 RGBA 레이어 하나이면 합성하지 않고 앱의 버퍼(공유 ColorBuffer)를 그대로 그 디스플레이의 프레임으로 올린다. 앱의 버퍼는 앱이 그린 알파(미리 곱한 값)를 그대로 가진다. Windows의 창은 그 프레임을 `DXGI_ALPHA_MODE_PREMULTIPLIED` 스왑체인으로 보인다.

**결정.** 프레임워크와 `services.jar`를 고치지 않는다. 에이전트가 창 목록에서 오버레이를 찾아 태스크와 같은 메시지로 알리고(`TaskUpdated.overlay`, ID는 0x40000000부터), hwcomposer가 레이어를 따로 내보내고, 호스트가 오버레이마다 창을 연다. 디스플레이 전체를 덮는 오버레이는 창 없이 모든 앱 태스크의 프레임 위에 합성한다.

**손잡이를 없애고 앱의 끌기로 모니터를 넘는 길 (2026-11-15 추가).** 소유자가 PC에서 FLO의 떠 있는 가사로 써 본 결과, 손잡이는 디자인이 마음에 들지 않았고, 손잡이로도 FLO 자신의 끌기로도 가사가 첫 모니터의 가장자리에서 멈췄다. 소스(PR #808 시점의 `dsa/host/core/src/compositor/overlay_windows.rs`, `dsa/host/platform/windows/src/app_window/overlay.rs`)를 읽어 찾은 까닭은 다음과 같다.
- 앱의 끌기: 창의 자리는 `OverlayPlane::place`(`overlay_windows.rs` 80~98행)가 `anchor.host + (guest - anchor.guest) × 배율`로 정한다. 평행 이동 하나에 한 모니터의 배율이다. 그런데 안드로이드는 `TYPE_APPLICATION_OVERLAY` 창을 디스플레이 0(3840×3840, 262dpi) 안에 묶어 두고, FLO도 끌 때 디스플레이 안으로 자리를 자른다. 그래서 창이 갈 수 있는 곳은 `anchor.host`에서 `(3840 - 오버레이 너비) × 배율`까지다. 100% 모니터의 배율은 96/262이므로 1407픽셀에서 오버레이 너비를 뺀 만큼이고, 처음 자리(`first_place`)가 그 범위를 첫 모니터의 작업 영역에 맞추므로 끌기는 첫 모니터 안에서 끝난다. 끌기가 끝나도 평면은 그대로라 다음 끌기도 같은 범위에 갇힌다.
- 손잡이: 손잡이를 끄는 동안에는 창만 옮기고 평면은 놓을 때 옮겼다(`overlay.rs`의 `end_drag`, 757~780행). 그 사이에 창 관리자의 `TaskSize`나 `Overlay`가 오면(가사가 줄마다 크기를 바꾸고, 배율이 다른 모니터로 넘어가면 `WM_DPICHANGED`의 답으로 온다) `place`(490~543행)가 옛 평면으로 창을 되돌렸고, `kept_on`이 그 자리를 첫 모니터의 작업 영역 안으로 들였다.

검토한 안은 셋이다.
- 게스트 디스플레이 0을 모든 모니터를 합친 바탕화면에 맞추기: 쓰지 않는다. 3840픽셀 디스플레이는 100% 모니터 두 대(5120픽셀)만 해도 그 밀도로 덮지 못한다(262dpi에서 13973픽셀이 필요하다). 하나의 배율로 맞추면 밀도가 다른 모니터에서 오버레이의 크기가 틀리고, 디스플레이를 키우면 앱 태스크의 밀도와 메모리가 바뀐다.
- 끌기 중 포인터가 다른 모니터로 넘어갈 때 평면을 다시 잡아 게스트 창을 디스플레이 안쪽으로 되돌리기: 쓰지 않는다. 게스트 창의 자리는 앱의 것이라 호스트가 옮길 수 없다. 되돌리려면 앱에 가짜 포인터 이동을 보내야 하고, 앱이 받는 포인터가 튀어 끌기가 흔들린다.
- 포인터가 디스플레이가 덮는 곳을 벗어나면 호스트가 끌기를 넘겨받기: 쓴다. 누르는 동안 앱이 포인터를 따라 오버레이를 옮긴 축(누른 뒤 포인터가 간 쪽과 같은 쪽으로 옮긴 축)은 창이 직접 포인터를 따른다. 거의 모든 앱의 끌기는 `updateViewLayout`으로 포인터가 간 만큼 창을 옮기므로, 디스플레이 안에서는 앱이 옮기는 자리와 같고, 디스플레이 가장자리에서 앱이 멈춘 뒤에도 창은 계속 간다. 이미 가장자리에 붙은 오버레이는 바깥쪽으로 옮겨질 수 없어 앱의 이동이 오지 않으므로, 포인터를 바깥쪽으로 8dp 넘게 밀면 그 축도 넘겨받는다. 양쪽에 다 붙은 띠는 넘겨받지 않는다. 앱이 옮기지 않는 누름(단추, 탐색 막대)은 아무것도 옮기지 않는다.

앱이 받는 포인터가 창의 이동에 끌려가면 안 된다. 에이전트는 창 기준의 좌표에 자기가 아는 오버레이의 자리를 더하는데, 창이 포인터를 그대로 따르면 창 기준 좌표가 멈추고, 앱은 자기가 옮긴 만큼 포인터가 따라온 것으로 보아 오버레이를 계속 밀어낸다. 그래서 누르는 동안에는 포인터를 누를 때의 평면(`누를 때의 게스트 자리 + (포인터 - 누를 때의 창 자리) / 누를 때의 배율`)으로 앱에 준다. 창이 움직이거나 다른 밀도의 모니터로 넘어가도 앱이 보는 포인터의 길은 안드로이드에서와 같다. 디스플레이 밖의 좌표로 주입한 이동도 입력 디스패처가 누름을 받은 창에 보낼 것으로 본다(`InputDispatcher`는 진행 중인 터치를 처음 닿은 창에 묶는다). 기기에서는 아직 보지 않았다. 누름이 끝나면 평면을 `(게스트 자리, 창 자리)`로 다시 잡고 앱마다 기억하며, 다음에 창을 그 자리의 모니터에서 연다. 그 뒤의 앱 이동(가장자리에 붙이는 애니메이션)은 그 자리에서 거리만큼 더해진다.

**기기에서 아직 확인하지 않은 것.** 이 조사는 소스 읽기다. 다음은 실제 이미지와 PC에서 확인해야 한다.
- 디스플레이 밖의 좌표로 주입한 터치 이동이 FLO에 그대로 가는지, FLO가 디스플레이 가장자리 근처에서 자리를 자르는 여백이 디스플레이의 64분의 1(60픽셀) 안인지(밖이면 가장자리에 붙은 가사를 바깥으로 미는 넘겨받기가 일어나지 않는다).
- 에이전트의 SELinux 도메인에서 리스너 등록이 되는지.
- 앱의 버퍼를 그대로 올렸을 때 렌더러의 복사가 앱이 그 버퍼를 다시 쓰기 전에 끝나는지(찢어짐이 없는지).
- `WS_EX_NOREDIRECTIONBITMAP` 창에 `WS_EX_LAYERED | WS_EX_TRANSPARENT`를 더했을 때 그림이 그대로 보이고 포인터가 통과하는지.

## R53. YouTube 시청 화면의 빈 댓글 칸과 초록색 미니플레이어: 앱 프로세스가 다른 밀도로 시작했다 (FR-4, FR-22, PR-7)

**본 것.** 소유자 PC(0.2.4-dev.23, Android 17 이미지, 200% 주 모니터와 125% 모니터, 창 1277x949 px)의 YouTube에서 세 가지를 보았다.

1. 시청 화면의 플레이어 아래(제목, 설명, 댓글)가 하얗게 비었다. `dumpsys activity top`에서 `#watch_info_panel`은 `0,0-893,409`, `#watch_player`는 `0,38-893,540`이었다.
2. 미니플레이어가 초록색 상자였고 재생과 닫기 단추만 보였다. 큰 플레이어는 맞는 정지 화면을 보였다.
3. 미니플레이어 아래 끝에 가는 회색 줄이 있었다.

**자료.** 이 저장소의 `dsa/guest/agent`(`TaskArranger`, `AndroidTaskActions.setCaptionInset`, `CachedProcesses`), `dsa/host/core/src/video.rs`, `video_slots.rs`, `dsa/host/platform/windows/src/picture_region.rs`, `video_decoder.rs`, `dsa/guest/codec2/src/`(`host_link.cpp`, `component.cpp`, `picture_region.cpp`), `dsa/kernel/patches/dsa-shared-memory.patch`, `docs/SPEC.md` FR-4, AOSP `frameworks/base`(main)의 `ActivityTaskManagerService.LocalService.preBindApplication`. 기기에서 돌리지 않았다. 아래 원인은 코드와 SPEC에 적힌 2026-11-14 측정에서 이끈 것이고, 확인은 아래 adb 절차로 한다.

**찾은 원인: YouTube의 프로세스가 태스크와 다른 밀도로 시작했다.**

1. 셋 다 2026-11-14 측정과 같은 모양이다. SPEC FR-4는 그날 YouTube를 125% 모니터(164 dpi)에서 200% 모니터(262 dpi)로 옮기자 "아래 탭, 미니플레이어 크기, 시청 화면의 댓글 열이 옛 밀도와 크기에 남아 겹치고 비었다"고, "미니플레이어가 초록색으로 남는다"고 적는다. YouTube는 밀도에 따른 값을 프로세스에 들고 있어 프로세스를 다시 시작해야만 고쳐진다. 그래서 #776이 YouTube를 시스템 방식으로 맞췄고, 시스템 방식에서는 창을 옮겨도 태스크의 밀도가 바뀌지 않는다.
2. 남은 길은 창을 여는 때다. `TaskArranger`는 새 태스크를 창이 열릴 모니터의 밀도로 시작한다(FR-4). 이것은 태스크의 밀도이고 프로세스의 밀도가 아니다. AOSP의 `preBindApplication`은 프로세스를 전역 구성(디스플레이의 밀도, 이 PC에서는 주 모니터의 262 dpi)으로 묶은 뒤, 그 프로세스를 기다리는 첫 액티비티가 있을 때만 그 액티비티의 구성을 따르게 한다("Let the application initialize with consistent configuration as its activity"). 그러므로 이미 떠 있던 프로세스는 처음 시작한 밀도를 그대로 가진다. 작업(job)이나 브로드캐스트로 액티비티 없이 시작한 프로세스는 디스플레이의 밀도를 가지고, 창을 닫은 뒤 캐시에 남은 프로세스는 마지막 태스크의 밀도를 가진다. 이런 YouTube를 다른 배율의 모니터에서 열면, 새 태스크는 164 dpi이고 프로세스가 계산해 둔 값은 262 dpi다. 모니터 사이로 옮긴 것과 같은 상태다. 창 1277x949 px의 시청 화면이 넓은 태블릿 배치(오른쪽 광고 칸, 893 px 플레이어)로 그려진 것도 이와 맞는다.
3. `CachedProcesses`는 창이 없는 캐시 프로세스를 30초 뒤에 끝내지만, 서비스를 돌리는 프로세스는 5분, 계속 다시 뜨는 프로세스는 더 오래 남는다. YouTube는 작업과 서비스로 자주 뜬다.
4. 인셋(FR-22)은 원인으로 보지 않는다. 위쪽 38 px은 태스크의 상태 표시줄과 캡션 바 인셋이고(`setCaptionInset`), 플레이어가 38에서 시작하는 것은 그 인셋만큼 띄운 것이다. `dumpsys activity top`이 보이는 것은 배치 상자(left, top, right, bottom)이고 `translationY`는 들어 있지 않다. 그래서 `#watch_info_panel`이 0에 있다는 것만으로는 실제로 그 자리에 그려졌는지 알 수 없다. 높이 409는 정확히 949 - 540이므로, 이동으로 플레이어 아래에 놓인 칸이 비어 있었을 수도 있다. 아래 절차 3이 이를 가린다.

**초록색 미니플레이어와 공유 메모리(PR-7).** 이 빌드에서 처음으로 그림 영역이 붙었으므로 먼저 의심했다. 읽은 것:
- 슬롯 쓰기와 알림의 순서. 호스트는 슬롯에 다 쓴 뒤 그 번호를 메시지로 보내고(`send_pictures`), 게스트는 메시지를 받은 뒤에 읽고, 프레임의 마지막 사본이 사라질 때 돌려준다(`SharedPicture`). 맞다.
- 위치와 줄 간격. 호스트의 `slot_offset`은 섹션 시작에서 잰 값이고 HCS 문서의 `StartOffset`은 0이다. 게스트는 머리가 있는 주소를 바탕으로 삼는다. 줄 간격은 양쪽 모두 `picture_stride`(너비를 2의 배수로 올림)이고, 게스트의 길이 계산(`stride * (h + ceil(h/2))`)은 호스트의 `nv12_len`과 같다.
- 주소의 단위. 0x80000을 바이트 주소로 보면 게스트 RAM 안이라 `region_intersects`가 거절하고, 페이지 번호(0x80000000)로 머리를 찾는다. 그래픽 영역(0x84000, 0x94000 페이지)과 겹치지 않는다.
- 커밋. 창 관리자는 슬롯에 처음 쓰기 전에 그 조각을 커밋하고, 게스트는 알림을 받은 슬롯만 읽는다.

  찾은 결함은 하나다. 마지막 스트림이 끝날 때 `StreamSlots::drop`은 잠금을 놓은 뒤 닿았던 범위를 버렸다(`discard`). 그 사이에 새 스트림이 열려 첫 슬롯(같은 자리)에 그림을 쓰면, 뒤늦은 버리기가 그 그림을 지운다. 버린 페이지의 내용은 정해지지 않고 0으로 읽힐 수 있으며, 0으로 된 NV12는 초록색이다. 플레이어가 새 표면으로 옮기며 디코더를 놓고 곧바로 새로 만들 때가 그 경우이고, 멈춘 영상이면 그 한 장이 계속 남는다. 다만 이 창은 짧고 프로세스 밀도 쪽이 관찰과 더 잘 맞으므로, 이것을 주된 원인으로 보지 않는다. 잠금을 쥔 채 버리도록 고쳤다(`pr7_a_stream_that_opens_while_the_last_one_is_discarded_keeps_its_first_picture`).

**미니플레이어 아래의 줄.** 토스트(#803)는 앱이 토스트를 띄울 때만 그 태스크에 그려지고, 오버레이(#808)는 태스크 밖의 `TYPE_APPLICATION_OVERLAY` 창만 따로 내보낸다. 미니플레이어는 YouTube 창 안의 뷰이므로 둘 다 닿지 않는다. 위쪽 인셋만 있고 아래쪽 인셋은 0이다(#760). 그래서 이 줄은 YouTube가 그린 것(미니플레이어의 진행 막대, 멈춤 상태의 회색 트랙)이 옛 밀도로 잰 자리에 남은 것으로 본다. 확인은 아래 절차 4다.

**고친 것.**
1. 에이전트(`LaunchDensities`). 호스트가 앱을 시작하기 직전(앱, 바로 가기, 알림 클릭)에, 그 앱에 태스크가 없고 프로세스가 배경에서 돌고 있으며 그 프로세스가 시작한 밀도가 이번 모니터의 밀도와 다르면, 앱의 배경 프로세스를 끝낸다(`killBackgroundProcesses`, 에이전트가 이미 가진 `KILL_ALL_BACKGROUND_PROCESSES`). 그러면 이어지는 시작이 새 프로세스를 그 밀도로 만든다. 프로세스의 밀도는 그 앱의 마지막 태스크가 사라질 때의 밀도이고, 태스크와 함께 본 적 없는 프로세스는 디스플레이의 밀도(`DisplayMetrics.DENSITY_DEVICE_STABLE`)다. 끝내지 않는 경우: 앱에 태스크가 있다, 프로세스가 액티비티를 쥐었거나 사용자가 보고 있다, 포그라운드 서비스를 돌린다(배경 재생), 끝내면 다른 앱의 프로세스까지 닿는다(`CachedProcesses`와 같은 셈), 밀도를 모른다. 끝낸 것과 남긴 까닭은 로그에 한 줄씩 남는다. 시험: `LaunchDensitiesTest`의 `fr4_*`, `HostRequestsTest.fr4_the_apps_processes_are_looked_at_before_the_app_or_its_shortcut_starts`.
2. 호스트(`video_slots.rs`). 위의 버리기와 새 스트림의 경합.

**치르는 것.** 다른 배율의 모니터에서 다시 연 앱은 캐시된 프로세스로 빨리 뜨지 않고 새로 시작한다(YouTube는 대략 1-2초). 같은 모니터에서 다시 열면 그대로다. 앱의 작업, 알람, 알림은 그대로이고(강제 중지가 아니다), 메모리가 부족할 때 활동 관리자가 캐시 프로세스를 끝내는 것과 같다.

**남은 것.**
- 처음 여는 앱(콜드 스타트)은 에이전트가 태스크에 밀도를 주는 일이 프로세스가 묶이기 전에 끝나야 맞는다. 보통은 그렇지만(포크와 앱 시작이 더 오래 걸린다) 보장되지는 않는다.
- YouTube 창 두 개를 배율이 다른 두 모니터에 두는 경우. YouTube는 창을 여러 개 열지 않으므로 지금은 생기지 않는다. 생기면 둘째 태스크를 첫 태스크의 밀도로 시작해야 하는데, 에이전트는 어느 앱이 시스템 방식인지 모른다(호스트만 안다).

**확인 절차(dispatching session, adb).** 고친 빌드를 넣기 전에 원인부터 확인할 수 있다.

1. 프로세스와 태스크의 밀도를 견준다. YouTube 창이 열린 채로
   `adb shell dumpsys activity processes com.google.android.youtube | grep -E "ProcessRecord|dpi"`
   `adb shell dumpsys activity activities | grep -E "com.google.android.youtube|dpi" | head -20`
   프로세스 쪽 구성의 `NNNdpi`가 태스크의 것과 다르면 이 원인이다. 같으면 원인이 아니다(아래 3, 4로 간다).
2. 우회로 확인한다. `adb shell am force-stop com.google.android.youtube` 뒤 호스트에서 같은 모니터에 YouTube를 다시 연다. 시청 화면에 제목과 댓글이 나오고 미니플레이어에 정지 화면이 보이면 이 원인이 맞다.
3. 칸이 실제로 어디 그려지는지 본다(이동 포함): `adb exec-out uiautomator dump /dev/tty | tr '>' '\n' | grep -E "watch_info_panel|watch_player|watch_info_watch_list"`. 칸이 `[0,540][893,949]`이면 자리는 맞고 내용이 비었다. `[0,0][893,409]`이면 정말로 플레이어 밑에 깔렸다.
4. 미니플레이어 아래 줄이 DSA의 레이어인지 본다: `adb shell dumpsys SurfaceFlinger --list | grep -iE "youtube|toast|overlay"`. YouTube 창의 레이어와 `SurfaceView` 말고 다른 것이 없으면 YouTube가 그린 것이다.
5. 고친 빌드에서: 125% 모니터에서 YouTube를 닫고 30초 안에 200% 모니터에서 다시 연다. `adb logcat -d -s DsaAgent | grep -E "ended the background processes of com.google.android.youtube|starts at .* in the process it has"`에 "ended the background processes ... started at 164 dpi"가 있고 시청 화면과 미니플레이어가 맞으면 고쳐진 것이다. "in the process it has"가 나오면 그 줄의 까닭(포그라운드 서비스 등)이 남긴 것이다.
6. 공유 메모리 쪽: 같은 절차에서 `dsa-wm.log`의 `video:` 줄에 "in shared memory"가 있고 미니플레이어가 맞으면 그림 영역은 무관하다. 영역을 끄고(`video_shared_memory_mb` 0) 같은 증상이 나와도 무관하다.

## R54. Play로 설치한 앱의 그림이 흐린 까닭: Play가 모니터 밀도에 맞는 낮은 밀도 분할만 내려 준다 (FR-4, FR-32)

**기준.** 2026-11-15 소유자 PC의 DSA(Android 17)에서 디스패처가 adb로 읽은 값이다. FLO(`skplanet.musicmate`, `installerPackageName=com.android.vending`)의 `playlist_cleanup_btn`은 60 dp `ImageView`이고, 그 그림 `btn_clean_up.png`는 설치된 분할 가운데 `drawable-xhdpi-v4`에만 60x60 px로 있다. xhdpi에서 60 px는 30 dp이므로 Android는 이것을 두 배로 늘려 그리고, 단추가 흐리다. 게스트는 `ro.sf.lcd_density=262`, `wm density` 262이고, 태스크는 모니터마다 164나 262로 그린다(FR-4). Play가 준 밀도 분할은 `split_config.hdpi`, `split_config.tvdpi`, `split_config.xhdpi`이고 xxhdpi와 xxxhdpi는 없다. 아래 자료는 모두 공개 소스이고, 빌드나 실행으로 확인한 것은 없다.

### Play가 기기의 밀도를 읽는 곳

- Play는 앱 번들에서 기기마다 분할 APK를 만들어 내려 준다. 밀도 분할은 기기의 밀도 하나에 맞는 것을 고르고, 그 기준은 기기가 알린 device configuration(`DeviceConfigurationProto.screenDensity`)이다. Play 스토어는 이 값을 Play 서버에 올리고(`uploadDeviceConfig`), 받은 토큰을 이후 요청에 붙인다.
- Play 스토어 6.0.5를 디컴파일한 공개 코드(`matrixxun/FMTech`의 `com/google/android/finsky/utils/PhoneDeviceConfigurationHelper.java`)는 `WindowManager`의 `getDefaultDisplay()`에서 `Display.getMetrics()`로 `DisplayMetrics`를 채우고, 그 `densityDpi`를 `DeviceConfigurationProto.screenDensity`에 넣는다. 만든 값은 필드에 한 번 캐시하고, 서버 토큰은 `FinskyPreferences.deviceConfigToken`에 둔다. 최신 Play 스토어의 코드는 난독화되어 있어 같은 줄을 확인하지 못했다. 이 연구는 그 경로가 바뀌지 않았다고 가정한다.
- microG(Play 서비스와 Play 스토어를 다시 구현한 공개 프로젝트)는 같은 값을 앱 자신의 `context.getResources().getDisplayMetrics().densityDpi`에서 읽는다(`play-services-base/core/src/main/java/org/microg/gms/common/DeviceConfiguration.java`, 결제 쪽은 `vending-app/.../billing/core/Utils.kt`). 이것은 Google의 코드가 아니라 재구현이다.
- AOSP(`frameworks/base` 94b4c163, Android 17)에서 `Display.getMetrics()`는 `DisplayInfo.getMetricsWithSize`를 거쳐 `densityDpi`를 `DisplayInfo.logicalDensityDpi`에서 가져온다(`core/java/android/view/DisplayInfo.java`). 앱의 `DisplayInfo`는 `DisplayManagerService`의 바인더 호출 `getDisplayInfo`가 호출한 앱의 uid로 준다. 이 호출은 이미 uid마다 다른 값(프레임 속도 재정의, `getDisplayInfoForOverrides`)을 준다. 반면 앱의 `Resources`는 밀도를 창 관리자가 보내는 `Configuration.densityDpi`에서 받는다. `ResourcesImpl.updateConfiguration`이 디스플레이 지표의 밀도를 설정의 밀도로 덮기 때문이다. 예외는 `Context.createDisplayContext`로 만든 컨텍스트다. `ResourcesManager.rebaseKeyForDisplay`가 그 디스플레이의 지표로 설정의 밀도를 채운다(`core/java/android/app/ResourcesManager.java`).
- `ro.sf.lcd_density`는 `DisplayMetrics.DENSITY_DEVICE_STABLE`의 출처이고 SurfaceFlinger의 시작 밀도다. 시스템 속성은 uid마다 다르게 줄 수 없고, 바꾸면 Android 자신의 밀도가 바뀐다. 소유자 결정(Android 자신의 밀도는 바꾸지 않는다)에 어긋난다.
- `<supports-screens>`와 `<compatible-screens>`는 Play의 필터다. 앱이 `compatible-screens`로 밀도를 나열하면 그 밖의 밀도인 기기에는 앱이 보이지 않는다. xxhdpi는 휴대폰에서 가장 흔한 밀도라, 이 필터에 걸려 앱이 사라질 위험은 지금의 262 dpi보다 오히려 작다.
- Play가 모든 밀도 분할을 내려 주게 하는 공개 스위치는 없다. 분할 선택은 서버의 일이다.

### 어느 분할이 골라지는가

- bundletool의 `ScreenDensitySelector`(Play가 쓰는 공개 도구, Android의 리소스 선택 규칙을 따른다고 적혀 있다)는 기기 밀도 d가 두 밀도 l과 h 사이에 있으면 `(2l - d) * h > d^2`일 때 l을, 아니면 h를 고른다. 축소가 확대보다 두 배 낫다는 규칙이다. 경계는 hdpi(240)와 xhdpi(320) 사이가 263.3, xhdpi와 xxhdpi(480) 사이가 364.0, xxhdpi와 xxxhdpi(640) 사이가 526.0이다.
- 262 dpi는 hdpi 쪽이다. 지금의 밀도로는 hdpi 분할이 온다. FLO에 xhdpi와 tvdpi(213) 분할도 있는 것은 Play가 본 밀도가 그동안 바뀌었다고 보면 맞는다. 213은 `ro.sf.lcd_density`가 없을 때 SurfaceFlinger의 기본값이고(`make-image.py`의 `DISPLAY_DPI` 설명), 1 dp = 1 DIP이던 2026-11-11 결정 이전에는 200%가 320 dpi였다. 그렇다면 Play는 이미 설치된 앱에도 새 밀도의 분할을 더하고, 옛 분할은 지우지 않는다. 이것은 남은 분할에 맞춘 설명이고, Play의 설치 기록으로 확인한 것은 아니다.
- 옛 분할이 남는 것은 중요하다. Android도 같은 규칙으로 고르기 때문에, 262 dpi에서 xhdpi와 xxhdpi가 모두 있으면 xhdpi를 쓴다(d가 둘보다 작으면 작은 쪽). xxhdpi 분할을 더 받아도 hdpi와 xhdpi 분할이 남아 있으면 FLO의 단추는 그대로 흐리다. 앱을 지우고 다시 설치해야 xxhdpi만 남는다.

### 정한 것

- Play 스토어(`com.android.vending`)와 Play 서비스(`com.google.android.gms`)에만, `DisplayManagerService`의 바인더 `getDisplayInfo`가 `logicalDensityDpi`를 480(xxhdpi)으로 알린다. 패치는 `dsa/guest/framework/patches/frameworks/base/android16`과 `android17`의 `0006-show-google-play-a-phones-density.patch`이고, 프레임워크 빌드가 만드는 `services.jar`에 들어간다. 호출한 uid의 앱 ID를 패키지 관리자(`PackageManagerInternal.getPackageUid`)에서 찾은 두 앱의 것과 비교하고, 그 목록은 10초마다 다시 찾는다. Google 앱은 첫 부팅 뒤에 설치되고, 패키지 관리자가 서기 전에 호출이 올 수 있기 때문이다. 디스플레이의 정보는 복사한 뒤 바꾸고, 밀도 말고는 바꾸지 않는다(픽셀 크기, 물리 dpi는 그대로다). 디스플레이가 이미 480 dpi 이상이면 그대로 알린다.
- 480을 고른 까닭: 364 이상이면 xxhdpi 분할만 오므로, 모니터 배율이 무엇이든(400%의 524 dpi까지) 결과가 같다. xxhdpi는 휴대폰의 주된 밀도라 앱 대부분이 이 밀도의 그림을 갖춘다. 640(xxxhdpi)은 내려받기가 더 크고, xxxhdpi 그림이 없는 앱에서는 어차피 xxhdpi 그림을 받는다.
- 이 방법은 Play가 `Display.getMetrics()`로 밀도를 읽는다는 가정에 기댄다. Play가 `Resources`의 밀도를 읽는다면 효과가 없다. 그 경우의 다음 길은 Android의 앱별 해상도 배율(`CompatModePackages`의 `DOWNSCALED_INVERSE`와 `DOWNSCALE_xx` 호환 변경)이다. 그 길은 `Configuration`, `Resources`, `Display` 모두의 밀도를 올리지만, Play의 창을 두 배에서 3.3배 해상도로 그린 뒤 줄여 보이므로 그 창의 그래픽 메모리가 4배에서 11배가 된다. 그래서 먼저 시도하지 않았다.
- 버린 길: `ro.sf.lcd_density`나 `wm density`를 올리는 것(Android 전체의 밀도가 바뀐다), Play 앱에 태스크 밀도를 높이는 것(Play의 화면이 커진다), 앱별 배율 공급자의 밀도만 따로 바꾸는 것(`CompatScale`의 `densityScaleFactor`, 같은 픽셀에서 dp가 커져 Play의 화면이 커진다).

### 비용과 위험

- 내려받기와 저장 공간: Play로 받는 앱의 밀도 분할이 hdpi에서 xxhdpi로 바뀐다. 비트맵 그림은 픽셀 수가 4배이므로, 그림이 많은 앱은 분할이 몇 MB 커진다. 벡터 그림과 코드는 그대로다. 크기는 재지 않았다.
- 메모리: `Resources`는 그림을 앱이 그리는 밀도로 줄여 디코드하므로 디코드된 비트맵의 크기는 그대로다. 디코드하는 동안 원래 크기의 임시 버퍼를 쓰고 CPU를 조금 더 쓴다.
- Play의 화면: Play 스토어와 Play 서비스가 `Display.getMetrics()`로 크기를 셈하는 곳이 있으면 그 값은 480 dpi 기준이다. 화면을 그리는 밀도는 그대로이고, `createDisplayContext`로 만든 컨텍스트에서 그리는 창만 480 dpi로 그려져 커진다. 그런 창이 있는지는 확인하지 못했다.
- Play의 기기 호환성과 인증: 기기가 알리는 밀도가 바뀌면 Play의 앱 필터(`compatible-screens`)가 달라진다. xxhdpi에서는 걸러지는 앱이 줄 것으로 본다. Play Integrity와 기기 인증은 밀도를 판정 기준으로 쓴다고 알려진 바가 없다. DSA는 인증된 기기가 아니므로(FR-32) 판정은 지금과 같다고 보지만, 확인하지 못했다.
- 이미 설치된 앱: 옛 분할이 남아 Android가 계속 낮은 밀도 그림을 고른다. 앱을 지우고 Play로 다시 설치해야 한다.

### 확인하지 못한 것

- 실기. 빌드하거나 실행하지 않았다. Play 스토어가 새 밀도를 읽는지, 캐시한 device configuration을 언제 다시 올리는지, 다시 설치한 FLO가 `split_config.xxhdpi.apk`만 받는지, 단추가 선명한지는 PC에서 본다.
- Play 서비스(체크인)가 밀도를 어디서 읽는지. 두 앱 모두에 같은 값을 주므로 어느 쪽이 기준이어도 맞는다.

## R55. 앱 다섯 개를 연 DSA가 4~5 GiB를 쓰는 까닭: 같은 시점으로 다시 맞춘 메모리 내역 (NFR-1, NFR-2)

**질문.** 소유자 PC에서 설정, FLO, YouTube, Play 스토어, Dragon Ball Legends(Unity 게임)를 열고 APKPure가 창 없이 떠 있을 때, 작업 관리자 기준 DSA가 5 GB 가까이 썼다. 그 메모리가 꼭 필요한지, 어디를 줄일 수 있는지 본다.

**방법.** 개발 빌드 28(Android 17 dev.28, Windows 11, Intel Arc 내장 GPU, 메인 192 dpi와 보조 120 dpi 모니터)에서 2026-11-15에 `dsa memory`, `dsa memory --json`, `dumpsys SurfaceFlinger`, `dumpsys meminfo`(전체와 게임), `/proc/meminfo`, 창 관리자와 렌더러의 주기 메모리 줄, Windows 프로세스 목록을 모았다. 빌드하거나 바꾼 것은 없다. 코드는 develop과 고정한 gfxstream(`.scratch/gfxstream`, DSA 패치 전)을 읽었다. 아래에서 **확인**은 모은 값이나 코드로 증명된 것이고, **추정**은 그렇지 않은 것이다.

**모은 값의 시점.** 처음 모은 파일들은 적어도 세 시점에서 왔다. 그래서 그대로 더하면 틀린다. `dsa-memory.txt`, `proc-meminfo.txt`, `meminfo.txt`는 같은 시점이다(게스트 전체 3635 MiB, VM 작업 집합 2278 MiB, 페이지 캐시 415 MiB). `mem.json`은 그 전이다(게스트 전체 4147 MiB, VM 작업 집합 2691 MiB). 두 시점 사이에 호스트가 VM을 512 MiB 줄였고(4224에서 3712 MiB), 페이지 캐시가 419 MiB 줄었다. 처음 보고한 "VM 2756"은 같은 2,755,784 KB를 1000으로 나눈 MB 값이다. 이 절의 합계는 같은 시점의 값만 더한다.

### 1. 렌더러의 메모리 줄

- 확인: 렌더러의 "by owner" 줄(`dsa/graphics/host/dsa_gfx_memory.cpp`)은 Vulkan 할당을 요청 크기로, (장치, 메모리)마다 한 번씩 센다(117-144행). "imported"는 Win32 핸들, fd, 호스트 포인터로 들여온 할당이라 다른 쪽의 메모리다(94-109행). "CPU-mapped"는 호스트 가시 메모리 종류, "GPU-only"는 나머지다.
- 측정값: 화면 버퍼와 창 텍스처는 GPU-only 692 MiB(147개), imported 107 MiB(5개). 게스트 장치 8개는 GPU-only 1289 MiB, CPU-mapped 290 MiB, imported 836 MiB(가장 큰 장치 1090 MiB).
- 겹침: imported 107 MiB는 창 관리자가 만든 태스크 창 다섯 개의 Direct3D 텍스처를 렌더러가 들여온 것이다(`compositor/hosts.rs:472`, `present.rs:344-385`). 게스트의 imported 836 MiB는 렌더러 화면 버퍼를 앱이 들여온 별칭과, 공유 그래픽 영역(최대 256 MiB, `dsa/host/core/src/graphics_memory.rs:33`)의 허가를 호스트 포인터로 들여온 것이다. 별칭이 아닌 메모리는 692 + 1289 + 290 = 2271 MiB이고, 렌더러 사적 메모리는 2247 MiB다.
- 추정: 두 값이 거의 같은 것은 Intel Vulkan 드라이버가 할당을 프로세스 사적 메모리로 잡기 때문으로 보인다. 사적 메모리(2247)와 작업 집합(1550)의 차이 697 MiB는 상주하지 않는 커밋 메모리다. 내장 GPU에서는 GPU 메모리도 시스템 RAM이다.

**화면 버퍼 147개와 SurfaceFlinger가 아는 57개.**

| 무엇 | 상태 | MiB | 개수 |
|---|---|---|---|
| SurfaceFlinger가 들여온 버퍼(아래 2개의 클라이언트 대상 포함) | 확인 | 427.2 | 57 |
| hwcomposer 태스크 대상: 태스크마다 2개, 512 px 단위로 올림(`task_composer.cpp:458-462`, `task_layout.cpp:437-458`) | 코드로 추정 | 148 | 10 |
| 나머지, 개당 약 1.5 MiB | 모름 | 약 117 | 약 80 |

나머지는 Play, YouTube, FLO의 하드웨어 비트맵(썸네일), SurfaceFlinger가 아직 받지 않은 큐 버퍼, 드라이버 패딩으로 보이지만(추정), 버퍼별 덤프 없이는 누수를 배제할 수 없다.

**지연 닫기 목록은 원인이 아니다(확인).** `dsa_gfx_init`은 `VirtioGpuNext:disabled`만 넘기고(`dsa_gfx_backend.cpp:222`), 그러면 gfxstream이 `NoDelayCloseColorBuffer`를 늘 켠다(`virtio-gpu-gfxstream-renderer.cpp:666-667`). 이때 마지막으로 닫힌 버퍼는 바로 지워지고(`FrameBuffer.cpp:1354, 1371-1375`), 지연 목록은 닫기가 진행 중인 게시와 겹칠 때만 찬다(712행). 그래서 "Destroyed N color buffers" 줄이 한 번도 없는 것은 정상이다. 렌더러 패치 0034의 전제("4K 영상을 닫은 뒤 580 MiB가 지연 목록에 남았다")는 틀린 것으로 보이며, 그 580 MiB에는 다른 원인이 있었다.

### 2. 3840x3840 클라이언트 대상

- 확인: SurfaceFlinger는 디스플레이 0용으로 `LegacyFramebufferSurface` 버퍼 두 개(각 57,600 KiB)를 잡는다. 클라이언트 합성이 쓰인다(`usesClientComposition=true`). YouTube 영상 SurfaceView(YV12, 1920x1080)가 CLIENT 레이어이고, 그 까닭은 hwcomposer가 호스트가 합성하지 못하는 YUV 버퍼를 클라이언트 레이어로 돌리기 때문이다(`dsa/guest/hwcomposer/src/display.cpp:223-227`, `cpu_upload_policy.cpp:10`의 `hostComposes`). hwcomposer는 클라이언트 대상에서 YouTube 부분을 잘라 보여 주므로(`task_composer.cpp:468-527`) 이 버퍼는 쓰인다. 같은 크기의 호스트 화면 버퍼 112.5 MiB가 렌더러의 692 MiB 안에 있다. 게스트 RAM으로는 거의 들지 않는다(Shmem 17 MiB).
- 줄이는 길: 호스트가 YUV 레이어를 직접 합성하면(호스트는 이미 YUV 화면 버퍼를 만든다, 렌더러 패치 0019와 0032) frameworks/native 0005가 마지막 클라이언트 프레임 1초 뒤 대상을 놓는다. 112.5 MiB와 영상 프레임마다의 3840x3840 GPU 합성을 아낀다. 위험은 색 정확도(BT.709 범위, YV12 평면 순서)와 YUV 형식마다 셰이더가 필요하다는 점이다.

### 3. 게임의 Unknown 메모리

- 확인: 게임의 TOTAL PSS 1,114,333 KB는 스왑을 포함한다(상주 819,266 + 스왑 295,067). 이름 없는 익명 메모리(`Unknown`)는 상주 691,916 KB와 스왑 266,843 KB, 약 936 MiB다. `Graphics 0`은 게스트에 GPU 메모리 계정(memtrack)이 없다는 뜻이라, 게임의 호스트 GPU 메모리(장치 최대 1090 MiB)는 Android와 lmkd에 보이지 않는다.
- 확인: 게스트 드라이버의 호스트 가시 메모리 사본은 이름 없는 익명 매핑이라(`dsa/graphics/include/dsa_shadow_memory.h:53`) Unknown에 들어간다. 사본은 공유 영역을 거치지 않는 호스트 가시 할당에만 있고, 호스트에서는 그것이 CPU-mapped 290 MiB(게스트 장치 8개 전체)다.
- 추정: 그래서 드라이버 사본은 게임 Unknown 936 MiB 중 많아야 약 290 MiB다. 나머지 646 MiB 이상은 게임 자체(Unity 할당기, IL2CPP 힙, 에셋의 CPU 사본)와 드라이버 스트림 버퍼이고, 호스트에 중복되지 않는다. 사본이 있는 만큼(최대 290 MiB)은 게스트와 렌더러 양쪽에 같은 바이트가 있다.
- 이 게임이 공유 영역(제로 카피, PR #795, #815)을 쓰는지는 모은 값으로 알 수 없다. 게임의 logcat에서 `host-visible memory is mapped from 256 MiB the host shares` 또는 `host-visible memory is copied through the stream: <까닭>`(mesa 0015:385-389), 렌더러의 `graphics memory: ... shared with the guest`와 `the memory shared with the guest is full` 줄로 확인한다.

### 4. VM

- 확인: 게스트가 쓰는 2243 MiB는 앱 1281, 페이지 캐시 415(Shmem 17), 커널 517(그중 zram 저장소 219 MiB가 압축된 앱 메모리 929 MiB를 담는다), 부팅 예약 77 MiB다. 풍선은 640 MiB인데 `dsa memory`는 이를 보이지 않는다. 스왑은 986 MiB 중 985 MiB를 쓰는데 빈 메모리는 1.39 GiB이고, `dumpsys meminfo`는 "status critical"이다.
- 확인: 빈 페이지 보고가 부팅 뒤 126,927 MiB를 보고했고, 그중 29,498 MiB(23%)는 다시 들여와 다시 보고했다. 메모리가 아니라 CPU 비용이다.
- 버릴 수 있는 페이지 캐시: 많아야 약 398 MiB(Cached에서 Shmem을 뺀 파일 LRU)이고, 그중 175 MiB는 실행 중인 프로세스에 매핑돼 바로 돌아온다. 실제로는 약 110~220 MiB다.
- DSA의 회수는 이 부하에서 의도대로 돌지 않는다(`dsa/guest/channeld/src/reclaim.rs:359-381`): 창이 5개 보이면 트림 목표가 768 MiB라 캐시 트림에 832 MiB의 버릴 수 있는 메모리가 필요하다. zram은 부팅 때 2 GiB의 50%로 정해져 VM이 커져도 늘지 않는다.

### 5. 호스트 프로세스

- 앱 창(앱마다 프로세스 하나, 다섯 개, 작업 집합 48~84 MiB, 사적 합계 254 MiB): 확인, 프로세스마다 자기 D3D11 장치, DXGI 팩토리, DirectComposition 장치를 만들고(`compositor/present.rs:237-305`, `app_window/mod.rs:243`) TSF, OLE, UI Automation을 시작한다. 프로세스를 나눈 까닭은 작업 표시줄 묶음과 작업 관리자의 앱 이름이다(`app_exe.rs:1-9`). 추정, 프로세스마다 약 45 MiB가 고정 비용이다.
- 창 관리자(사적 147 MiB): 기본 힙 72 MiB 중 DSA 자신의 것은 10 MiB, 나머지는 D3D11 런타임, 드라이버, 영상 디코더 장치다.
- DSA 설정 앱(DsaSettings.exe, 작업 집합 324 MiB, `dsa memory`에 없음): 자체 포함 .NET 8 WPF이고 ReadyToRun이 없다. 시작할 때 모든 페이지의 뷰 모델을 만들고(`App.xaml.cs:10-22`), 앱 아이콘을 256 px 그대로 디코딩하며, 페이지가 폴링하는 동안 3~5초마다 `dsa.exe`를 띄운다. 창을 닫으면 끝나므로 열려 있을 때만 메모리를 쓴다.

### 같은 시점의 합계 (겹침 제외)

| 부분 | MiB |
|---|---|
| VM 작업 집합 2278에서 디스크 파일 페이지 115 MiB를 뺀 값 | 2163 |
| 렌더러 작업 집합 | 1550 |
| 창 관리자 작업 집합 | 111 |
| 앱 창 다섯 개(공유 페이지를 다섯 번 세지 않도록 사적 메모리) | 254 |
| DSA 설정 앱 작업 집합 | 324 |
| dsa-hostd 작업 집합 | 31 |
| **합계** | **4433 (약 4.3 GiB)** |

렌더러의 상주하지 않는 사적 메모리 697 MiB가 내장 GPU의 시스템 RAM이라면(추정) 상한은 5130 MiB다. 소유자가 본 "약 5 GB"는 이쪽으로 보이지만 증명되지 않았다. 렌더러의 imported 943 MiB(별칭), 장치별 "largest" 합계(imported 포함), 풍선과 보고된 빈 페이지는 어디에도 더하지 않았다. 그래픽과 영상 섹션의 페이지가 VM 작업 집합과 렌더러, 창 관리자 양쪽에 있을 수 있어 최대 256 + 64 MiB가 겹쳐 셌을 수 있다(`host_memory.rs:106-115`가 VM의 공유 작업 집합을 모두 디스크 파일로 센다).

### 알려진 방법으로 줄일 수 있는 양 (약 0.5 GiB)

| 항목 | MiB | 방법 | 위험 |
|---|---|---|---|
| 3840x3840 클라이언트 대상 | 112.5 | 호스트가 YUV 레이어 합성 | 색 정확도 |
| 드라이버 사본 | 최대 290 | 게임이 공유 영역을 쓰게 함(먼저 쓰는지 확인) | 낮음 |
| 앱 창 프로세스 | 약 180 | 하나로 합치거나 장치 대신 DirectComposition 표면 핸들을 넘김 | 작업 관리자의 앱 이름 |
| DSA 설정 앱 | 150 이상 | 뷰 모델 지연 생성, 아이콘 48 px 디코딩, 최소화 때 타이머 정지, ReadyToRun 또는 `GCConserveMemory` | 낮음 |
| 버릴 수 있는 페이지 캐시 | 110~220 | 회수 기준 조정 | 앱 전환 지연 |
| 태스크 대상 올림 단위 512에서 256 px | 30~40 | | 크기 조절 중 재할당 증가 |

그 밖에: zram을 지금 메모리에 맞춰 키우거나 VM이 커진 뒤 다시 만든다. 빈 메모리가 넉넉할 때 lmkd의 스왑 부족 기준을 완화한다(지금은 1.4 GiB가 비어 있어도 캐시 앱을 죽일 수 있다). `dsa memory`에 풍선을 보인다.

### 남은 의문을 확정할 진단 (DSA에 없는 것)

1. 렌더러 화면 버퍼 덤프: 버퍼마다 핸들, 크기, 형식, 만든 프로세스, 연 프로세스들, 나이, 마지막 게시 시각, hwcomposer 대상이나 클라이언트 대상인지. gfxstream의 화면 버퍼 표를 잠금 아래에서 훑으면 되고 `dsa` 명령 뒤에 둔다.
2. 렌더러 owner 줄에 게스트 장치마다 프로세스 이름과 pid를 붙이고, imports를 화면 버퍼 들여오기와 공유 영역 허가로 나눈다.
3. 게스트 드라이버 사본 매핑에 `PR_SET_VMA_ANON_NAME`으로 이름(`[anon:dsa-vk-copy]`)을 붙여 dumpsys와 smaps에서 앱별로 보이게 하고, mesa가 몇 분마다 프로세스별 합계를 한 줄 남긴다.
4. 공유 영역 사용량: 커밋 최고치, 프로세스별 허가 바이트, 거절 이유별 횟수.
5. 렌더러와 앱 창도 창 관리자처럼 메모리 내역과 GPU 메모리 수치를 로그에 남긴다.
6. `dsa memory`가 설정 앱과 dsa-hostd를 포함하고, 사적 작업 집합(작업 관리자의 열), 풍선을 보이며, VM 공유 작업 집합에서 디스크 파일 페이지와 섹션 페이지를 나눈다.
7. 같은 시점의 모든 값을 한 번에 모으는 스냅샷 명령(channeld 커널 로그와 렌더러 로그 포함).

**결정.** 이 절은 조사다. 줄이는 작업은 1.0 뒤 메모리 작업에서 위 진단(1, 3, 6, 7)을 먼저 넣고 그 수치로 확인한 뒤 고른다. 설정 앱 메모리 줄이기는 위험이 낮아 먼저 해도 된다. SPEC은 바꾸지 않았다.

## R58. YouTube에 남은 수정 목록 (1.0 뒤, FR-4, FR-22, PR-7)

**배경.** 2026-11-15 소유자가 창 처리를 개발 빌드 19로 되돌린 뒤(#826, #827) "YouTube 창 처리는 정상"이라고 확인했다. 남은 YouTube 문제는 위험해서 1.0 출시 뒤에 고치기로 했다. 이 절은 그 목록이다. 아직 고친 것은 없다. 각 항목의 상태는 2026-11-15 개발 빌드 28~30 기준이다.

| # | 문제 | 지금 상태 | 할 일 | 관련 커밋과 근거 |
|---|---|---|---|---|
| 1 | 앱 바 위아래 여백이 들쭉날쭉하다 | 소유자가 이전에 보고. 위쪽 상태 표시줄 인셋과 아래쪽 내비게이션 바 인셋을 여러 번 바꾸었다 | 여백을 다룬 커밋을 되돌린다(소유자 결정). 어느 커밋까지 되돌릴지 소유자와 먼저 정한다 | 후보: #634(창에 제목 표시줄 높이의 상태 표시줄 인셋), #725/#726(아래 24 dp 인셋), #738(제스처 내비게이션), #760(아래 인셋 0) |
| 2 | 미니 플레이어 아래 그림자가 너무 진하다 | 소유자 보고 | 그 그림자를 진하게 만든 수정을 되돌린다(소유자 결정). 어느 커밋인지 먼저 찾는다 | 후보: #760(아래 인셋 0으로 미니 플레이어가 창 바닥에 닿음), 오버레이·토스트 변경(#803, #808)은 R53에서 무관으로 판단 |
| 3 | 시청 화면에서 댓글과 영상 정보가 안 보인다 | 개발 빌드 28에서 `watch_info_panel`이 0~409 px(플레이어 아래 540 px부터가 맞다)에 놓였다. R53은 앱 프로세스가 태스크와 다른 밀도로 시작한 탓으로 추정했다. 그 수정(#821의 LaunchDensities)은 #826에서 되돌렸다 | 창 처리를 19로 되돌린 지금 다시 재현해 본다. 재현되면 R53의 adb 절차로 프로세스와 태스크 밀도를 비교한다 | R53, #821, #826 |
| 4 | 미니 플레이어가 초록색으로만 나온다 | 개발 빌드 23에서 봄. #821의 영상 슬롯 경합 수정(`video_slots.rs`)은 남아 있다 | 다시 재현해 보고, 남으면 `dsa-wm.log`의 `video:` 줄과 공유 영역 사용을 본다 | R53, PR-7, #797 |
| 5 | 하단 바가 창 밖으로 잘린다 | 개발 빌드 26에서 태스크 크기(433x610)와 게스트 화면(954x919)이 어긋남. #818, #821이 원인이었고 둘 다 되돌렸다 | 다시 재현되는지만 본다 | #818, #821, #826 |
| 6 | 다른 배율 모니터로 옮길 때의 동작 | 화이트리스트(`SYSTEM_SCALED_BY_DEFAULT`)로 기본값이 시스템 모드다. 소유자는 시스템 모드에서 모니터가 바뀌면 화면 크기만 조정되기를 바란다 | 소유자가 따로 지시한다 | #776, FR-4 |
| 7 | 4K 재생이 아직 조금 느리다 | 영상 제로 카피는 #797로 구역이 실제로 붙었다. 재생 속도는 재지 않았다 | 4K60 재생의 fps와 `video:` 줄의 단계를 잰다 | PR-7, #782, #797 |
| 8 | 4K 영상을 닫은 뒤 렌더러 메모리 | R55: 3840x3840 클라이언트 대상 112.5 MiB가 YouTube 영상(YV12)을 클라이언트 합성하느라 쓰인다 | 호스트가 YUV 레이어를 직접 합성하게 한다(R55 2절) | R55 |

**순서 제안.** 3, 4, 5는 창 처리를 되돌린 지금 다시 재현부터 한다(되돌림으로 사라졌을 수 있다). 1, 2는 되돌릴 커밋을 소유자와 정한 뒤 한 번에 한 커밋씩 되돌리고 기기에서 확인한다. 6은 소유자 지시를 기다린다. 7, 8은 메모리와 성능 작업에서 측정과 함께 한다.

## R57. dxg 그래픽 경로: Hyper-V GPU 준가상화 위의 Mesa d3d12와 Dozen (INTENT D4, PR-3, NFR-7)

질문: INTENT D4의 대안 경로, 곧 게스트의 `/dev/dxg`(WSL이 쓰는 GPU-PV) 위에 Mesa의 d3d12(OpenGL ES)와 Dozen(Vulkan)을 두고 버퍼를 호스트 합성기와 나누는 경로를 DSA의 VM에서 열 수 있는가. 무엇이 필요하고, 무엇이 막는가.

답(2026-11-11): **호스트와 커널 쪽은 열 수 있다. 사용자 공간이 막는다.** HCS로 WSL과 같은 GPU 할당을 요청할 수 있고, DSA 커널은 이미 dxgkrnl을 내장하고 있다. 그러나 Mesa의 두 드라이버가 올라서는 Direct3D 12 런타임(`libd3d12.so`, `libd3d12core.so`)과 DXCore(`libdxcore.so`), 그리고 GPU 회사의 사용자 모드 드라이버는 모두 Microsoft와 GPU 회사의 비공개 바이너리이고, glibc로 빌드되어 안드로이드(bionic)의 링커가 올리지 못한다. 열린 대체물은 찾지 못했다. 그래서 이번 단계는 호스트 설정 뒤의 비활성 골격만 넣는다.

### 확인한 버전

| 대상 | 버전 |
|---|---|
| WSL | `microsoft/WSL` `master` `c7a28eb1` (2026-11-10). `src/windows/common/hcs.cpp`, `hcs_schema.h`, `HcsVirtualMachineBackend.cpp`, `src/windows/service/exe/WslCoreVm.cpp`, `CMakeLists.txt`, `packages.config`, `msipackage/package.wix.in` |
| WSL 커널 | `linux-msft-wsl-6.18.54.1` (`d504d40a`), DSA가 고정한 태그. `drivers/hv/dxgkrnl/`, `include/uapi/misc/d3dkmthk.h`, `arch/x86/configs/config-wsl`, `arch/arm64/configs/config-wsl-arm64` |
| Mesa | `main` `e04357c4` (2026-11-10). `src/gallium/drivers/d3d12/`, `src/microsoft/vulkan/`, `docs/features.txt`, `meson.options` |
| AOSP | `frameworks/native` `main`의 `vulkan/libvulkan/driver.cpp`, `opengl/libs/EGL/Loader.cpp` |
| 호스트 | 이 PC(Windows 11 Pro 26300)의 `C:\Program Files\WSL\lib`와 `C:\Windows\System32\DriverStore\FileRepository`의 리눅스 라이브러리 |
| HCS 스키마 | Microsoft Learn의 HCS schema reference (2026-11-11 확인) |

### 방법

- WSL의 원본에서 GPU를 붙이는 코드 경로(`AddGpu`, `AddMirroredGpu`)와 MMIO 설정을 읽었다.
- 커널 태그의 dxgkrnl 원본과 두 아키텍처의 WSL 설정에서 `CONFIG_DXGKRNL`과 그 의존을 확인했다.
- Mesa `main`의 d3d12와 Dozen 원본에서 런타임을 여는 곳과 보고하는 Vulkan 판, 확장 목록(`docs/features.txt`)을 읽었다.
- 이 PC에 있는 WSL의 D3D12와 DXCore 라이브러리, GPU 회사 드라이버 패키지의 리눅스 라이브러리를 실행하지 않고 ELF 헤더만 읽어 `DT_NEEDED`와 기계 종류를 뽑았다(`.scratch/d4-dxg/probe/elf_needs.py`).
- 아무것도 빌드하거나 실행하지 않았다. GPU 할당, 버퍼 공유, 성능은 실기로 확인하지 않았다.

### 호스트: Windows와 HCS

- **드라이버 조건.** GPU-PV의 연산 경로는 WDDM 2.9 드라이버부터다. WDDM 2.5 이상은 GPU 가상화를 지원하지만, WSL의 `/dev/dxg`가 쓰는 경로는 2.9가 필요하다고 Microsoft가 밝혔다([DirectX ❤ Linux](https://devblogs.microsoft.com/directx/directx-heart-linux/)).
- **할당 방식.** WSL은 VM을 만드는 문서에 GPU를 넣지 않는다. VM이 시작한 뒤 수정 요청 하나로 붙인다(`WslCoreVm.cpp`의 `m_backend->AddGpu({})`, `hcs.cpp`의 `AddMirroredGpu`).
  - 요청: `ResourcePath` `VirtualMachine/ComputeTopology/Gpu`, `RequestType` `Update`, `Settings` `{ "AssignmentMode": "Mirror", "AllowVendorExtension": true }`.
  - `DisableGdiAcceleration`, `DisablePresentation`은 스키마 2.7 이상이고 빌드 22545 이상일 때만 넣는다. 그 전 호스트는 이 필드가 있는 요청을 거절한다(`IsDisableVgpuSettingsSupported`).
  - 스키마 문서의 `GpuConfiguration`은 `AssignmentMode`(`Disabled`, `Default`, `List`, `Mirror`), `AssignmentRequest`, `AllowVendorExtension`을 2.0부터 둔다. `Mirror`는 "지금과 앞으로의 GPU를 모두 할당"이다. GPU-PV의 `List`는 장치 인터페이스와 `0xffff`를 주면 HCS가 빈 파티션을 찾는다([HCS schema reference](https://learn.microsoft.com/en-us/virtualization/api/hcs/schemareference)).
  - WSL 밖의 HCS VM에 이 요청이 통하는지는 원본만으로 판단했다. WSL도 일반 HCS 호출(`HcsModifyComputeSystem`)을 쓰고 WSL 전용 권한을 따로 쓰지 않으므로 통할 것으로 본다(추론, 실기 미확인).
- **MMIO 창.** WSL은 높은 MMIO 창을 기본 16 GiB로 두고(`DEFAULT_HIGH_MMIO_GAP_IN_MB`), 게스트 주소를 36비트로 잡아 그 꼭대기에 창의 시작을 고정한다(`HighMmioGapInMB`, `HighMmioBaseInMB`, `MaximumGuestAddressBits = 36`). 두 필드는 스키마 2.3부터 있어 DSA의 문서(2.3)에 넣을 수 있다. dxgkrnl은 CPU로 잠근 호스트 GPU 메모리를 이 창으로 게스트에 매핑한다(아래). DSA의 VM은 메모리를 호스트 크기까지 늘리므로 시작을 고정하면 그 상한이 생긴다. 그래서 골격은 크기만 주고 위치는 HCS에 맡긴다. 그래도 되는지는 실기로 확인해야 한다.
- **사용자 모드 라이브러리의 출처.** WSL은 GPU가 켜지면 9P로 세 폴더를 게스트에 읽기 전용으로 보인다. `%SystemRoot%\System32\DriverStore\FileRepository`(GPU 회사 드라이버 패키지, 리눅스용 사용자 모드 드라이버가 들어 있다), `%SystemRoot%\System32\lxss\lib`(있을 때만, 이 PC에서는 NVIDIA의 CUDA 라이브러리만 있다), WSL 설치 폴더의 `lib`(`libd3d12.so`, `libd3d12core.so`, `libdxcore.so`).
  - WSL은 이 셋을 Microsoft 내부 NuGet 피드의 패키지에서 가져온다(`packages.config`의 `Microsoft.Direct3D.Linux` 1.611.1, `Microsoft.DXCore.Linux.amd64fre`/`arm64fre` 10.0.26100.1, `CMakeLists.txt`의 "Architecture-specific nuget packages from the OS repo"). 공개 NuGet에는 없다(nuget.org 404). WSL 원본(MIT)에는 이 바이너리의 원본이 없고, 설치 폴더의 `NOTICE.txt`에도 이것의 라이선스가 없다.

### 게스트 커널

- dxgkrnl은 WSL 커널 트리의 `drivers/hv/dxgkrnl`(GPL-2.0)에 있고, `config-wsl`과 `config-wsl-arm64` 모두 `CONFIG_DXGKRNL=y`다. DSA의 조각은 이것을 끄지 않으므로 **지금 배포되는 DSA 커널에도 이미 들어 있다.**
- `Kconfig`: `tristate`, `HYPERV`와 64비트에 의존, `DMA_SHARED_BUFFER`와 `SYNC_FILE`을 고른다.
- `dxgmodule.c`: 모듈이 시작할 때 `misc_register`로 `/dev/dxg`를 만든다. GPU와 상관없다. VMBus 채널 둘(`HV_GPUP_DXGK_GLOBAL_GUID`, `HV_GPUP_DXGK_VGPU_GUID`)과 가상 PCI 장치(`1414:008e` 렌더, `1414:008a` 연산 전용)에 붙는다. 호스트가 GPU를 할당하지 않으면 붙을 것이 없다.
- 사용자 공간 인터페이스는 `include/uapi/misc/d3dkmthk.h`(GPL-2.0 WITH Linux-syscall-note)의 D3DKMT ioctl이다. 열린 헤더라 사용자 공간 코드가 직접 쓸 수 있다.
- 결정: `dsa/kernel/dxg.config`가 `CONFIG_DXGKRNL=y`와 그 의존(VMBus, dma-buf, sync file, Hyper-V 가상 PCI)을 두 아키텍처에 고정한다. 업스트림이 바꾸면 빌드의 조각 검사가 멈춘다.

### 게스트 사용자 공간: Mesa와 그 아래

- **Mesa가 여는 것.** d3d12 Gallium 드라이버는 `util_dl_open("libd3d12.so")`로 D3D12 런타임을 열고(`d3d12_screen.cpp`), 리눅스에서는 `libdxcore.so`로 어댑터를 찾는다(`d3d12_dxcore_screen.cpp`). Dozen도 `libd3d12.so`를 연다(`dzn_device.c`). 이 둘이 없으면 두 드라이버 모두 장치를 내지 못한다. Mesa의 원본은 MIT이고, Mesa가 쓰는 DirectX-Headers도 MIT다. 그 아래의 런타임과 DXCore만 비공개다.
- **런타임 아래.** D3D12 런타임은 다시 GPU 회사의 사용자 모드 드라이버를 연다. 이 PC의 드라이버 패키지에 그것이 있다: NVIDIA `nvsm.inf_amd64_*\libnvwgf2umx.so`, Intel `iigd_dch.inf_amd64_*\libigd12umd64.so`, `libigd12um64xe2.so` 등.
- **ELF로 본 것.** 모두 x86_64(`e_machine` 62)이고 glibc를 요구한다.

  | 파일 | `DT_NEEDED` |
  |---|---|
  | WSL `libd3d12.so` | `libc.so.6`, `libpthread.so.0`, `libm.so.6`, `libdl.so.2` |
  | WSL `libd3d12core.so` | 위와 같고 `libdxcore.so` |
  | WSL `libdxcore.so` | `libc.so.6`, `libpthread.so.0`, `libm.so.6`, `libdl.so.2` |
  | NVIDIA `libnvwgf2umx.so` | 위와 같고 `librt.so.1` |
  | Intel `libigd12umd64.so` | `libstdc++.so.6`, `libm.so.6`, `libgcc_s.so.1`, `libc.so.6` (`GLIBC_2.34`까지) |

  안드로이드의 bionic은 `libc.so`, `libm.so`, `libdl.so`라는 이름이고 glibc의 기호 판을 주지 않는다. 그래서 이 파일들은 안드로이드 프로세스에 올라가지 않는다.
- **WSA.** dxgkrnl 패치의 소개는 "WSL을 움직이고, 곧 WSA를 움직일" 드라이버라고 썼다([patch v2 00/24](https://patchew.org/linux/cover.1644025661.git.iourit@linux.microsoft.com/)). Microsoft는 WSA를 위해 Mesa의 EGL/GLES를 D3D12 준가상화 위에서 돌리는 패치를 냈다(Mesa MR !13532, "android: A few patches towards d3d12 support for Windows Subsystem for Android"). 페이지는 봇 차단으로 열지 못했다. WSA가 bionic용 런타임을 어떻게 얻었는지는 확인하지 못했다. 어느 쪽이든 WSA 이미지의 Microsoft 바이너리는 C1과 NFR-7이 금한다.
- **열린 대체물.** 찾지 못했다. vkd3d와 vkd3d-proton은 반대 방향(D3D12를 Vulkan 위에)이다. D3DKMT ioctl은 열려 있지만, 그 위에서 GPU 회사의 사용자 모드 드라이버를 부르는 D3D12 런타임과 DDI를 새로 쓰는 것은 큰 일이고, 그래도 회사 드라이버는 비공개에 glibc다.

### Mesa d3d12와 Dozen의 안드로이드 쪽 상태

- **Dozen의 Vulkan 판.** `DZN_API_VERSION`은 1.2이고 `conformanceVersion`은 0.0.0.0(적합성 미통과)이다. `docs/features.txt`에서 `dzn`은 "Vulkan 1.0 -- all DONE"에만 있고 1.1, 1.2, 1.3 줄에는 없다. 1.3의 개별 확장 가운데 `VK_KHR_dynamic_rendering`, `VK_KHR_synchronization2`는 있고 `VK_KHR_maintenance4`는 없다. 안드로이드는 13 이상으로 출시하는 장치에 Vulkan 1.3을, 16 이상에 1.4를 요구한다([Implement Vulkan](https://source.android.com/docs/core/graphics/implement-vulkan)).
- **안드로이드 창 시스템.** Dozen에는 `VK_ANDROID_native_buffer`(안드로이드 Vulkan 로더가 스왑체인에 쓰는 것)도, `VK_ANDROID_external_memory_android_hardware_buffer`도, `VK_EXT_external_memory_dma_buf`도 없다(`docs/features.txt`, `dzn_device.c`에 android 언급 없음). 외부 메모리는 Win32 핸들과 불투명 fd, D3D12 리소스와 힙 핸들뿐이다. 그래서 지금 Dozen은 안드로이드에서 창에 그리지 못하고, gralloc 버퍼를 가져오지 못한다.
- **ANGLE on Dozen.** ANGLE의 안드로이드 Vulkan 백엔드는 gralloc 버퍼를 하드웨어 버퍼 확장으로 가져온다. 위 확장이 없으므로 ANGLE은 Dozen 위에서 창에 그리지 못한다고 본다(추론, 실기 미확인). 두 겹의 변환(GLES에서 Vulkan, Vulkan에서 D3D12)이기도 하다.
- **d3d12의 OpenGL ES.** `docs/features.txt`에서 d3d12는 GLES 3.1까지이고 3.2 줄에는 없다. DSA는 앱과 Play에 GLES 3.2를 알린다(`OPENGLES_VERSION`). d3d12로 바꾸면 그 값을 내려야 하고, Play가 숨기는 앱이 생긴다. 또 PR-3은 모든 앱의 GLES를 ANGLE로 정했다. 그래서 골격에서 d3d12 GLES는 기본이 아니고 `androidboot.dsa.egl=dxg`로만 고른다.
- **안드로이드 EGL과 gralloc.** WSA 패치의 설명(검색 결과의 인용)은 DRM 장치 없이 시작하려고 swrast 경로를 빌려 쓰고, 안드로이드에서는 `kms_swrast`만 되므로 VGEM을 쓴다고 했다. dxg로 그린 결과를 안드로이드 버퍼에 담으려면 dxg 할당으로 버퍼를 만드는 gralloc(AIDL allocator와 mapper)이 따로 있어야 한다. 지금 이미지의 minigbm은 vkms의 dumb 버퍼(공유 메모리)를 주므로 그대로는 GPU 메모리가 아니다.
- **성능 보고.** Mesa 이슈 #4761("Gallium d3d12 backend performance is slow")이 있다. 내용은 열지 못했다.

### 버퍼를 호스트 창에 복사 없이 올리기

- GPU-PV에서 게스트의 할당은 처음부터 호스트 GPU 메모리에 있다. 남은 일은 그 리소스를 DSA 합성기(`dsa-wm`)가 열 수 있는 NT 핸들로 바꾸는 것이다.
- dxgkrnl에는 그 요청이 있다. `LX_DXSHAREOBJECTWITHHOST`(`_IOWR(0x47, 0x44, struct d3dkmt_shareobjectwithhost)`)는 장치와 객체 핸들을 받아 전역 VMBus 채널로 `DXGK_VMBCOMMAND_SHAREOBJECTWITHHOST`를 보내고, 호스트가 준 `object_vail_nt_handle`을 돌려준다(`dxgvmbus.c`). 이름의 VAIL은 WSLg가 VM 경계 너머로 창을 보내는 방식이다. 그 밖에 `LX_DXSHAREOBJECTS`, `LX_DXOPENRESOURCEFROMNTHANDLE`, `LX_DXCREATESYNCFILE`, `LX_DXOPENSYNCOBJECTFROMNTHANDLE2`가 있다.
- 돌려받은 핸들이 어느 호스트 프로세스의 핸들 표에 있는지(VM 작업자 프로세스로 보인다), 다른 프로세스가 어떻게 여는지는 원본에 없다. SYSTEM으로 도는 DSA 서비스가 그 프로세스에서 `DuplicateHandle`로 `dsa-wm`에 넘기고, `dsa-wm`이 `ID3D11Device1::OpenSharedResource1`로 여는 것이 가설이다. 지금 렌더러가 프레임을 넘기는 방식(`dsa_gfx_backend.h`의 D3D11 공유 NT 핸들 텍스처)과 같은 끝이 된다. 이 가설이 첫 실험이다.
- WSLg의 2020년 발표는 D3D12 경로에서 스왑체인으로 GPU 복사 한 번이 남고, 복사가 없으려면 vGPU가 있어야 한다고 했다([XDC2020 X11 and Wayland applications in WSL](https://lpc.events/event/9/contributions/611/attachments/702/1298/XDC2020_-_X11_and_Wayland_applications_in_WSL.pdf)). 공유 메모리는 virtio-fs와 VAIL이다([WSLg Architecture](https://devblogs.microsoft.com/commandline/wslg-architecture/)).
- 동기화: 게스트의 sync file과 호스트의 D3D11 펜스 사이를 잇는 방법도 확인해야 한다(`LX_DXCREATESYNCFILE`이 출발점).

### gfxstream 원격과 비교한 기대

측정은 없다. 아래는 원본으로 본 추론이다.

- **호출마다의 직렬화가 없어진다.** 지금은 Vulkan 호출을 직렬화해 Hyper-V 소켓으로 보내고 호스트가 디코드해 실행한다. dxg에서는 게스트 사용자 모드 드라이버가 명령 버퍼를 만들고, 커널 경계(VMBus 메시지)는 제출과 할당 같은 D3DKMT 호출 때만 넘는다.
- **CPU로 매핑한 메모리를 바로 쓴다.** gfxstream 경로는 Hyper-V가 호스트 GPU 메모리를 게스트에 매핑해 주지 않아 사본을 두고 맞춘다(DSA의 gfxstream 패치 0003, R26의 guest/mesa 0005와 0007). dxgkrnl은 `dxgvmb_send_lock2`가 받은 `cpu_visible_buffer_offset`을 `dxg_map_iospace`로 게스트의 높은 MMIO 창에 매핑한다(`io_remap_pfn_range`, 캐시하지 않으면 write-combine). 유니폼, 정점, 스테이징 버퍼를 자주 쓰는 3D 게임에서 차이가 가장 클 것이다.
- **잃는 것.** Dozen은 SPIR-V를 DXIL로 바꾸고 Vulkan의 의미를 D3D12에 맞춰 흉내 낸다. ANGLE까지 두면 변환이 두 겹이다. 일반 앱은 지금보다 느려질 수도 있다. 게스트 쪽 셰이더 변환은 게스트 CPU와 메모리를 쓴다.
- PR-3의 측정 기준(일반 앱 스크롤, GLES 게임, Vulkan 게임의 프레임 시간, CPU, 게스트와 호스트 메모리)으로 비교해야 판단할 수 있다.

### 막는 것

1. **라이선스: D3D12 런타임과 DXCore.** Microsoft의 비공개 바이너리다. C1(열린 소스만)과 NFR-7(모든 구성 요소의 소스 공개, Apache-2.0과 함께 배포 가능)에 따라 DSA가 실을 수 없다. 사용자 PC의 WSL 폴더에서 실행 때 읽게 하는 것(싣지 않음)은 배포가 아니지만, C1의 취지에 맞는지는 소유자가 정할 일이다. WSL이 없는 PC에는 그 파일도 없다.
2. **라이선스: GPU 회사의 사용자 모드 드라이버.** 사용자 PC의 드라이버 패키지에 있고, 사용자가 설치한 Windows 드라이버의 일부다. DSA가 싣지 않고 실행 때 읽는 것이 WSL의 방식이다.
3. **glibc와 bionic.** 위 다섯 파일이 모두 glibc용이라 안드로이드 프로세스에 올라가지 않는다. 길은 셋이다. (a) Microsoft와 회사가 bionic판을 내는 것(DSA가 어찌할 수 없다), (b) 게스트 안에 glibc로 도는 렌더 서버를 두고 앱이 그리로 보내는 것(다시 원격이지만 VM 경계는 넘지 않는다. CPU 매핑 이점은 서버 프로세스에만 남는다), (c) 한 프로세스에 두 libc를 올리는 것(TLS와 스레드가 충돌해 믿을 수 없다).
4. **Dozen의 안드로이드 지원.** `VK_ANDROID_native_buffer`, 하드웨어 버퍼 확장, Vulkan 1.3이 없다. 적합성도 통과하지 않았다. 안드로이드의 창과 gralloc에 그리려면 Mesa에 그 부분을 새로 써야 한다.
5. **gralloc.** dxg 할당으로 버퍼를 만들고 그 핸들을 호스트에 넘기는 allocator와 mapper가 없다.
6. **호스트 쪽 핸들.** `object_vail_nt_handle`을 `dsa-wm`이 여는 방법이 문서에 없다.
7. **GLES 3.2와 PR-3.** d3d12는 GLES 3.1까지이고, PR-3은 모든 앱의 GLES를 ANGLE로 정했다.

### 결정

- 이번 단계는 아무것도 바꾸지 않는 골격만 넣는다(브랜치 `feat/d4-dxg-path`).
  - 호스트: `dsa-hostd`의 설정 파일 키 `gpu_paravirtualization`(기본 꺼짐). 켜면 VM 문서의 `HighMmioGapInMB`를 16384로 두고, 커널 명령줄에 `androidboot.dsa.gpu=dxg androidboot.dsa.vulkan=dxg`를 넣고, VM이 시작한 뒤 위의 `Mirror` 요청을 보낸다. 호스트가 거절하면 로그를 남기고 VM은 그대로 돈다.
  - 커널: `dsa/kernel/dxg.config`(위).
  - 이미지: `make-image.py --dxg-drivers <폴더>`(기본 없음). 폴더의 `vulkan.dxg.so`, `libEGL_dxg.so`, `libGLESv1_CM_dxg.so`, `libGLESv2_dxg.so`와 `lib/`의 라이브러리를 vendor에 같은 프로세스 HAL로 싣고, product `build.prop`이 `vulkan-${ro.boot.dsa.vulkan:-ranchu}.prop`과 `egl-${ro.boot.dsa.egl:-angle}.prop`을 가져온다. `/dev/dxg`는 `gpu_device`로 붙이고 `ueventd.rc`로 그래픽 클라이언트에 연다. glibc용 라이브러리와 D3D12 런타임, DXCore, GPU 회사 드라이버 이름의 파일은 거절한다. 그래서 지금 그 폴더로 만든 이미지는 장치를 얻지 못한다.
- INTENT D4, PR-3, NFR-7은 바꾸지 않았다. 바꿀지는 소유자가 정한다.

### 다음 단계(제안)

1. 실기에서 GPU 할당만 시험한다: 설정을 켜고 부팅한 뒤 게스트 커널 로그에 dxgkrnl이 어댑터를 찾았는지, `/dev/dxg`에서 어댑터를 열거할 수 있는지(D3DKMT ioctl만 쓰는 작은 도구로). 거절되면 그 HRESULT. 높은 MMIO 창의 위치를 HCS에 맡겨도 되는지.
2. 호스트 핸들 실험: 게스트에서 할당 하나를 `LX_DXSHAREOBJECTWITHHOST`로 넘기고, 돌려받은 값을 서비스가 VM 작업자 프로세스에서 복제해 `dsa-wm`이 D3D11로 열 수 있는지.
3. 소유자 결정 두 가지: 사용자 PC에 있는 Microsoft와 GPU 회사 바이너리를 싣지 않고 실행 때 읽는 것을 C1 아래에서 허락하는지, 허락한다면 glibc 렌더 서버(3의 b)를 받아들이는지.
4. 1과 2가 되면 Mesa 쪽 일을 잰다: Dozen의 `VK_ANDROID_native_buffer`와 하드웨어 버퍼, dxg gralloc. 그 전에는 Mesa를 이미지에 넣지 않는다.

### 확인하지 못한 것

- 실기 동작 전부: HCS가 DSA의 VM에 GPU를 붙이는지, 높은 MMIO 창 위치, 게스트의 어댑터 열거, 핸들 공유, 성능.
- WSA가 bionic용 런타임을 어떻게 얻었는지, Mesa MR !13532와 이슈 #4761의 내용(gitlab.freedesktop.org의 봇 차단).
- WSL `lib` 폴더의 세 라이브러리에 붙은 라이선스 조건. 설치 폴더에도 원본 저장소에도 문서가 없다.
- arm64 호스트의 같은 파일들. 이 PC는 x86_64다.
- GPU-PV 할당이 유휴 메모리 반환(NFR-2)에 주는 영향.
## R56. macOS Virtualization.framework에서 호스트와 게스트가 페이지를 함께 보는 수단과 그 최소 판 (PR-7, FR-26, FR-29)

2026-11-16. PR-7은 macOS 호스트가 "macOS 27 이상(`VZCustomVirtioDevice`의 공유 메모리 영역)"에서 공유 메모리를 쓴다고 적었다(R42). 이 주장과, 페이지 공유에 쓸 만한 다른 API가 각각 어느 판에 생겼는지를 다시 확인했다.

### 확인한 것과 방법

Apple 개발자 문서의 기호 페이지를 마크다운 판(`https://developer.apple.com/documentation/virtualization/<기호>.md`)으로 받아, 머리의 `availability` 값을 읽었다. 2026-11-16에 받았다. WWDC 2026 세션 224("macOS 27의 가상화")가 검색에 나왔으나 영상 내용은 보지 않았다.

| 기호 | 문서의 판 | 뜻 |
|---|---|---|
| `VZCustomVirtioDevice` | macOS 27.0 | 앱이 구현을 주는 virtio 장치 |
| `VZCustomVirtioDeviceConfiguration.sharedMemoryRegions` | macOS 27.0 | 장치가 게스트에 알리는 virtio 공유 메모리 영역 |
| `VZCustomVirtioDeviceConfiguration.maximumAllowedSharedMemoryRegionCount` | macOS 27.0 | 영역 수의 상한(값은 문서에 없다) |
| `VZVirtioSharedMemoryRegionConfiguration(regionID:size:)` | macOS 27.0 | 영역 하나의 ID와 크기 |
| `VZVirtioSharedMemoryRegion` | macOS 27.0 | 실행 중에 호스트 메모리를 영역에 매핑하고 걷는다 |
| `VZVirtioFileSystemDevice`, `VZVirtioFileSystemDeviceConfiguration` | macOS 12.0 | virtiofs. 문서에 DAX 창이나 캐시 창 설정이 없다 |
| `VZVirtioTraditionalMemoryBalloonDevice` | macOS 11.0 | 전통적 풍선. 목표 크기만 정한다. 공유가 아니라 반환 수단이다 |
| `VZUSBDevice`, `VZUSBMassStorageDevice`, `VZXHCIControllerConfiguration` | macOS 15.0 | 디스크 이미지로 만든 USB 저장 장치의 핫플러그. 호스트의 실제 USB 장치를 붙이는 API는 없다 |

Virtualization 문서의 "Memory" 묶음에는 풍선 장치만 있고, "Custom Virtio drivers" 묶음에 위의 맞춤 장치가 있다. 이 밖에 공개 API로 호스트와 게스트가 페이지를 함께 보는 길(pmem, IVSHMEM, 파일 기반 게스트 메모리)은 찾지 못했다.

### 결론

1. PR-7의 "macOS 27 이상"은 맞다. 수단은 `VZCustomVirtioDevice`에 `VZVirtioSharedMemoryRegionConfiguration`로 영역을 알리고, 실행 중에 `VZVirtioSharedMemoryRegion`으로 호스트 메모리를 그 영역에 매핑하는 것이다. 매핑 함수의 정확한 서명과 영역 수 상한, 매핑 단위(페이지 크기 정렬)는 기호 페이지 머리만으로는 확인하지 못했다. SDK 헤더나 실기로 확인할 일이다.
2. macOS 26 이하에는 페이지를 함께 보는 공개 수단이 없다. 그 판의 macOS 호스트는 복사 경로를 쓴다.
3. FR-29: macOS의 virtiofs(`VZVirtioFileSystemDevice`)는 macOS 12부터 있지만 DAX가 없다. 그래서 PR-7의 "파일 공유 페이지 캐시" 후보는 macOS에서 virtiofs만으로는 안 되고, 맞춤 virtio 장치의 공유 영역으로 따로 만들어야 한다. Linux는 crosvm과 virtiofsd의 DAX 지원을 따로 확인해야 한다(이번에는 확인하지 않았다).
4. FR-26: Virtualization.framework는 호스트 USB 장치를 VM에 직접 붙이지 못한다. 그래서 일반 USB 장치는 하이퍼바이저의 직접 연결이 아니라 호스트가 IOKit으로 장치를 열고 게스트의 `vhci_hcd`로 넘기는 USB/IP 방식을 쓴다.

### 확인하지 못한 것

- WWDC 2026 세션 224의 내용과 macOS 27 릴리스 노트의 해당 줄. 문서의 `availability` 값만 근거로 삼았다.
- `VZVirtioSharedMemoryRegion`의 매핑 함수가 받는 메모리의 조건(R42가 적은 "VM을 가진 프로세스의 메모리여야 한다")과 해제 뒤 페이지를 돌려주는 동작. 실기에서 재야 한다.
- 맞춤 virtio 장치가 게스트 리눅스 커널의 어떤 드라이버와 붙는지(장치 ID 범위). DSA가 커널 드라이버를 따로 둔다는 R42의 계획을 따른다.

### 자료

- https://developer.apple.com/documentation/virtualization/vzcustomvirtiodevice
- https://developer.apple.com/documentation/virtualization/vzvirtiosharedmemoryregion
- https://developer.apple.com/documentation/virtualization/vzvirtiosharedmemoryregionconfiguration
- https://developer.apple.com/documentation/virtualization/vzcustomvirtiodeviceconfiguration/maximumallowedsharedmemoryregioncount
- https://developer.apple.com/documentation/virtualization/custom-drivers
- https://developer.apple.com/documentation/virtualization/vzvirtiofilesystemdevice
- https://developer.apple.com/documentation/virtualization/vzvirtiotraditionalmemoryballoondevice
- https://developer.apple.com/documentation/virtualization/memory
- https://developer.apple.com/documentation/virtualization/vzusbdevice
- https://developer.apple.com/documentation/virtualization/vzusbmassstoragedevice
- https://developer.apple.com/videos/play/wwdc2026/224/

**결정.** PR-7의 macOS 최소 판(27)은 그대로 두고, 수단과 이 근거를 PR-7에 적었다. macOS 26 이하는 복사 경로다.

## R59. 다른 안드로이드 앱 창으로 포커스가 넘어갈 때 게임이 멈추는 신호와 그것을 막는 곳 (FR-42)

2026-11-27. FR-42의 "게임 포커스 유지"는 켠 앱이 다른 안드로이드 앱 창으로 포커스가 넘어가도 멈추지 않는 것이다. #1022의 방식(호스트가 `setFocusedTask`로 게스트 포커스를 옮긴다)은 이 경우에 효과가 없었다. 안드로이드에는 포커스를 가진 창이 하나뿐이고, 키가 그 창으로 가야 하므로 게임은 어차피 포커스를 잃는다.

### 확인한 것과 방법
- 소스: `frameworks/base`를 framework-lock.json이 고정한 리비전(Android 16 `45034f06`, Android 17 `94b4c163`)으로 `android.googlesource.com`에서 파일 단위로 받아 0001~0010을 적용한 사본에서 읽었다. 빌드하지 않았다.
- 앱이 포커스를 잃었다고 듣는 길은 둘이다.
  1. `onTopResumedActivityChanged(false)`: 다른 태스크가 맨 위 재개 활동이 되면 `ActivityRecord.scheduleTopResumedActivityChanged`가 `TopResumedActivityChangeItem`을 보내고, 앱 프로세스의 `ActivityThread.handleTopResumedActivityChanged`가 활동이 재개 상태일 때 `reportTopResumedActivityChanged`로 알린다. 항목의 `postExecute`는 처리 결과(`activityTopResumedStateLost`)를 윈도 매니저에 돌려준다. 윈도 매니저는 다음 활동에 맨 위를 주기 전에 이것을 기다리므로, 서버에서 항목을 보내지 않으면 다음 앱이 시간 초과까지 기다린다.
  2. `onWindowFocusChanged(false)`: 입력 디스패처가 포커스 창을 옮기면 `ViewRootImpl.windowFocusChanged`, `handleWindowFocusChanged`, `dispatchFocusEvent`를 거쳐 `mView.dispatchWindowFocusChanged`가 뷰와 `DecorView`를 통해 활동에 알린다. 같은 곳에서 `mAttachInfo.mHasWindowFocus`, `ImeFocusController`, 입력 단계, 포인터 캡처가 포커스를 따른다. 키가 가는 곳은 이 창 포커스다.
- Unity가 반응하는 신호: `ViewRootImpl.dispatchCompatFakeFocus`의 주석과 로그("unity bug workaround")가 Unity 같은 엔진이 창 포커스를 기다린다고 적는다. Unity의 `UnityPlayerActivity`는 `onWindowFocusChanged`를 엔진에 넘긴다. 2026-11-23 소유자 PC의 로그(`.scratch/mv-click/logcat.txt`)에서 다른 창을 누를 때마다 `input_focus: ViewRootImpl focus=false for com.ustwo.monumentvalley/...`가 남는다.

### 결정
- 패치 0011(`frameworks/base`, android16과 android17)이 두 신호를 모두 앱 프로세스에서 막는다. 윈도 매니저의 셸 명령 `dsa-keep-focus set [PACKAGE...]`가 패키지 목록을 정하고, 모든 `TopResumedActivityChangeItem`이 그 활동의 패키지가 목록에 있는지 싣는다.
- `ActivityThread`는 표시된 활동이 재개 상태인 동안 맨 위 잃음을 알리지 않는다. 상태 기록과 `activityTopResumedStateLost`는 그대로라 다음 활동이 기다리지 않는다. 멈출 때(`performPauseActivityIfNeeded`)는 안드로이드가 원래 하듯 `onPause` 전에 알린다.
- `ViewRootImpl`은 다른 앱의 태스크가 맨 위이고 창이 보이는 동안 창 포커스 잃음을 뷰에 알리지 않는다. 창 포커스 자체(`mHasWindowFocus`, IME, 입력 단계)는 그대로 따르므로 키와 IME 입력은 포커스를 가진 창에만 간다. 맨 위 잃음 소식보다 창 포커스 잃음이 먼저 오면 300 ms 기다리고, 그 안에 오지 않으면(같은 앱의 다른 창으로 간 경우) 알린다. 창이 숨으면 그때 알린다.
- 목록은 기존 앱별 목록 메시지 `CaptionCompat`(`keep_focus`)로 호스트에서 에이전트로 가고, 에이전트가 셸 명령으로 넘긴다. #1022의 `FocusTask`와 호스트의 `FocusKeeper`는 지웠다.

### 확인하지 못한 것
- 빌드와 실행 전부. 실제 PC에서 Monument Valley를 켠 채 다른 앱 창을 눌러 계속 도는지, 끈 채로는 지금처럼 멈추는지, 키가 포커스 창에만 가는지는 프레임워크 빌드 뒤 손으로 확인해야 한다.
- Monument Valley가 `onTopResumedActivityChanged`에도 반응하는지는 앱 코드를 보지 않아 모른다. 두 신호를 모두 막으므로 결과는 같다.

## R60. 시스템 강제 배율에서 FLO의 플레이어 바와 탭 바 사이가 벌어지는 까닭 (FR-4)

2026-11-27. 1.0.1-dev.31(#1034 포함)에서 FLO(`skplanet.musicmate`)를 시스템 강제로 두면 다른 크기는 맞는데 플레이어 바와 아래 탭 바 사이 여백만 이상했다(주, 보조 모니터 모두). 기기에는 손대지 않고, 이미 받아 둔 뷰 덤프와 FLO APK만 읽었다.

### 확인한 것과 방법

- 뷰 덤프(`dumpsys activity top`, 소유자 PC, 2026-11-25). 주 모니터에서 새로 연 FLO(262 dpi, 창 높이 1423 px): `mainPlayerLayout` 위끝 1240, 미니 플레이어 92 px(1240..1332), `mainTab` 1331..1423(92 px). 보조 모니터의 FLO(164 dpi, 창 높이 937 px, 태스크 40으로 새로 시작한 것): 위끝 822, 미니 플레이어 57 px(822..879), `mainTab` 880..937. 패널이 접혀 보이는 높이는 183 px(262 dpi)와 115 px(164 dpi)로 둘 다 112 dp이고, 플레이어 바와 탭 바의 틈은 -1 px와 1 px로 반올림 차이다. 두 덤프 모두 처음 연 밀도의 것이라, 옮긴 뒤의 덤프는 없다.
- APK(`.scratch/flo-apk/base.apk`)의 dex를 `.scratch/flo-blur/dis.py`로 읽었다. 패널은 FLO가 가져다 쓴 `com.skplanet.musicmate.ui.view.sliding.SlidingUpPanelLayout`(umano AndroidSlidingUpPanel)이다. 생성자가 `umanoPanelHeight`를 `TypedArray.getDimensionPixelSize`로 읽어 필드 `g`에 한 번 넣고, `getPanelHeight()`가 `g`(와 목록 메뉴가 열렸을 때 `umanoOptionHeight`)를 돌려주며, `onMeasure`와 `onLayout`이 매번 이 값으로 패널을 놓는다. `setPanelHeight`를 부르는 곳은 앱 안에 없다. `main_activity.xml`의 `umanoPanelHeight`는 `@dimen/main_control_height` = 112 dp, 탭 바 높이는 `@dimen/main_tab_height` = 56 dp이다.

### 결론

0010은 프레임워크가 가진 크기(레이아웃 매개변수, 패딩, 글자 크기, 드로어블)만 바꾸고, 앱 클래스의 필드에 든 크기는 그대로 두었다. 그래서 262 dpi에서 연 FLO를 164 dpi로 옮기면 `g`가 183 px로 남아(새로 열면 115 px) 패널이 68 px 높이 서고, 미니 플레이어(57 px)와 탭 바(57 px) 사이가 1 px 대신 69 px가 된다. 반대로 164에서 262로 옮기면 `g`가 115 px로 남아 플레이어 바가 탭 바 뒤로 69 px 들어간다. #1034의 다시 배치는 같은 `g`로 다시 놓으므로 바꾸지 못했다.

**결정.** 0010을 넓혔다. 앱 클래스의 뷰를 처음 변환할 때, 뷰가 기록해 둔 원본 레이아웃(`View.getSourceLayoutResId()`)에서 그 뷰가 만들어진 요소(클래스와 id로 찾는다)를 다시 읽고, 요소에 적힌 속성과 그 style의 속성 가운데 치수인 것을 옛 밀도로 계산한다. 앱 클래스(프레임워크 클래스에 닿기 전까지)의 인스턴스 `int`와 `float` 필드 가운데 그 값을 그대로(또는 자르거나 반올림해) 가진 것을 찾아 다른 크기와 같은 비율로 바꾸고, 다음 변환부터는 같은 필드를 바꾼다. 0과 ±1은 찾지 않는다. 이 일은 뷰를 변환할 때만 일어나므로, 강제 밀도 변경을 받지 않는 프로세스는 아무것도 더 하지 않고 아무것도 더 들고 있지 않다. 처음 안은 뷰 생성자와 `TypedArray`에서 읽는 크기를 모든 앱에서 적어 두는 것이었으나, 강제가 아닌 앱까지 비용을 치르므로 버렸다. 같은 모양(속성의 크기를 필드에 두고 배치하는 사용자 정의 뷰)의 다른 앱도 같이 맞는다.

### 확인하지 못한 것

- 실기. 프레임워크 빌드 뒤 PC에서 FLO를 시스템 강제로 두고, 주와 보조 모니터에서 새로 연 것과 옮긴 것의 플레이어 바와 탭 바 사이를 dp로 견줘야 한다. 옮긴 뒤의 뷰 덤프는 아직 없다.
- 앱이 코드에서 화면 밀도로 계산한 크기(`density * 68` 같은 기본값)와 뷰 밖의 객체에 둔 크기는 여전히 바뀌지 않는다.
- 우연히 레이아웃의 치수와 같은 값을 가진, 크기가 아닌 필드도 바뀐다. 0과 ±1을 빼고, 그 뷰가 만들어진 요소의 치수와 같은 것만 보므로 드물다고 보지만, 실제 앱에서 세어 보지는 않았다. 기본 style(`defStyleAttr`)에서만 오는 치수는 보지 않는다.

## R61. 쉬는 게스트 커널의 영구 메모리 페이지 구조와 회수할 수 없는 slab (NFR-1)

2026-11-28. 1.0.1-dev.39(#1058부터 #1062까지 포함)를 앱 없이 켜 두면 VM이 여전히 약 540 MiB였다. 부팅 10분 뒤 `dsa memory snapshot`에서 "page structures of the mapped disks and of added memory"가 68 MiB, 회수할 수 없는 slab이 81 MiB였다. 이 둘 가운데 커널 몫을 나눴다. 기기와 바탕 화면은 건드리지 않았고, 빌드도 실행도 하지 않았다.

### 기준

| 자료 | 버전 |
|---|---|
| 스냅숏 `android/kernel-memory-report.txt`, `android/proc-meminfo.txt`, `host/memory.txt`, `host/cur.log`(그 부팅의 콘솔) | 1.0.1-dev.39, 이미지 `17.0.0-16373615-15.1-dev.39`, 커널 `6.18.54.1-dsa` |
| 커널 원본 `mm/slub.c`, `mm/memremap.c`, `mm/mm_init.c`, `fs/dax.c`, `drivers/nvdimm/pmem.c`, `fs/debugfs/inode.c`, `kernel/trace/trace.c`, `drivers/android/binder.c`, `drivers/block/loop.c`, `block/blk-mq.c`, `block/blk-sysfs.c`, `lib/Kconfig.debug`, `Microsoft/config-wsl{,-arm64}` | `linux-msft-wsl-6.18.54.1`(`.scratch/kernel-memmap-slab/src`, sparse) |
| AOSP `system/sepolicy/private/genfs_contexts`, `system/apex/apexd/apexd_loop.cpp` | `main`, 2026-11-28 |

### 영구 메모리의 페이지 구조

- 콘솔(`cur.log` 251-256): `namespace0.0: maps 2420 MiB of its 2420 MiB region`(시스템 디스크), `namespace1.0: maps 370 MiB of its 2420 MiB region`(추가 기능 디스크). 페이지 구조는 4 KiB마다 64바이트이므로 시스템 디스크 37.8 MiB, 추가 기능 디스크 5.8 MiB다(계산). #1061의 GPT 크기 패치는 시스템 디스크에서는 줄일 것이 없지만, 추가 기능 디스크에서는 2050 MiB 몫인 32 MiB를 줄이고 있다. 죽은 코드가 아니므로 둔다.
- 장치에 두기(`map=dev`, altmap). pfn 정보 블록과 그 뒤의 페이지 구조 자리를 이름 공간 안에 두고, 커널이 부팅 때 모든 페이지 구조를 그 자리에 쓴다(`memmap_init_zone_device`). 영역은 호스트가 읽기 전용으로 매핑한 이미지이고(`ReadOnly`, `ND_REGION_READONLY`) 모든 사용자의 VM이 같은 사본을 연다. `nd_pfn_init`도 읽기 전용 영역에는 정보 블록을 쓰지 않는다. HCS의 `ReadOnly`는 장치 단위라, 쓸 수 있는 조각을 같은 장치에 겹칠(`Mappings`) 수도 없다. 쓸 수 없다.
- 페이지 구조 없는 DAX. 6.18의 fsdax는 매핑할 때마다 페이지 구조에 폴리오를 만든다(`fs/dax.c`의 `dax_folio_init`이 `prep_compound_page`를 부른다). pmem은 페이지를 매핑할 때만 블록 장치에 DAX를 준다(`pmem.c` 509). 그래서 구조 없이 매핑하려면 mm과 fs의 깊은 곳을 바꿔야 한다.
- 꼬리 페이지 구조 공유(`vmemmap_shift`, `ARCH_WANT_OPTIMIZE_DAX_VMEMMAP`). device-dax만 쓰고, fsdax는 위처럼 꼬리 구조에 쓰므로 읽기 전용으로 공유할 수 없다.
- 쓰는 부분만 매핑하기. DAX로 마운트하는 것은 super 안의 논리 파티션뿐이고, 그 앞의 GPT, vbmeta, boot, init_boot, vendor_boot는 141 MiB(2.2 MiB의 페이지 구조)다. super는 2 MiB에 맞지 않는 자리(141 MiB)에서 시작하고, 페이지 구조가 없는 앞쪽을 DAX로 마운트하면 커널이 없는 구조를 읽는다. 블록 I/O에는 이어진 커널 매핑이 하나 있어야 하는데, 앞은 `memremap`, 뒤는 `devm_memremap_pages`로 나누면 이어지지 않는다. 2 MiB를 위해 이 위험을 지지 않는다.
- 결론: 시스템 디스크의 37.8 MiB는 이 커널에서 DAX를 쓰는 값이다. 줄이려면 DAX를 쓸지(게스트 페이지 캐시를 덜 쓰는 것과 맞바꾼다)를 소유자가 다시 정해야 한다.

### 회수할 수 없는 slab

- `meminfo`: Slab 106 MiB, SReclaimable 23 MiB, SUnreclaim 81 MiB. `slab-total 199 98396 28305`: 캐시 199개, 96 MiB, 그 가운데 28 MiB는 쓰는 객체가 없는 자리다. 보고는 가장 큰 40개(89 MiB)만 적었고, 회수 가능 여부는 적지 않았다. 아래 분류는 캐시 이름으로 한 것이다(회수 가능으로 센 7개의 합 21.3 MiB가 SReclaimable 23 MiB와 맞는다).
- 프로세스 수를 따르는 것(약 27 MiB): `vm_area_struct` 11.5, `task_struct` 5.3, `maple_node` 3.1, `anon_vma` 1.9, `anon_vma_chain` 1.8, `filp` 1.8, `sighand_cache`, `pid`. 스레드 846개, system_server 238개. 커널 설정으로는 줄지 않고 프로세스를 줄여야 한다.
- 범용 kmalloc(약 25 MiB): 4k 5.2, 1k 3.6, 2k 3.1, 8k 3.0, 512 2.1, 192 1.8, cg-4k 1.2, cg-2k 1.0 등. 누가 잡았는지는 `/proc/allocinfo`(`build.sh --memory-profile`)로만 나뉜다.
- sysfs와 cgroup의 `kernfs_node_cache` 4.3 MiB(32330개). slab마다의 sysfs 항목(캐시마다 약 30개), cgroup 134개의 파일, 루프 장치 64개의 블록 장치 파일이 큰 몫으로 보이지만 세지 않았다.
- 설정과 정책으로 정해진 것: `ftrace_event_field` 1.2 MiB(커널에 들어 있는 추적점의 필드, Android 추적이 쓴다), `avtab_node`와 `ebitmap_node` 1.8 MiB(SELinux 정책). 해시 표는 slab이 아니고 이미 명령줄로 줄였다.
- 부분적으로 쓰이는 slab. `task_struct`(4032바이트)와 `kmalloc-4k`는 32 KiB slab에 8개씩 들고, slab은 8개가 다 풀려야 돌아간다. 각각 2.0, 2.5 MiB가 빈 자리다. SLUB는 slab 크기를 최소 객체 수(4코어에서 16)로 정한다. `slab_min_objects=1`이면 낭비가 16분의 1을 넘지 않는 가장 작은 크기를 고르므로(`calculate_order`), 이 둘은 한 페이지에 하나가 되어 빈 자리가 없다(합 4.6 MiB, `kmalloc-cg-4k`, `biovec-max` 포함, 계산). 잘 맞지 않는 크기(`sighand_cache` 2112바이트 등)는 지금처럼 큰 slab에 남는다. 2k, 1k, 512 캐시도 slab당 객체가 줄어 빈 자리가 줄 것이지만 얼마인지는 객체가 풀리는 순서에 달려 계산하지 않았다.
- debugfs. `debugfs_inode_cache` 1.9 MiB(2961개)와 그 dentry(약 0.5 MiB, 계산)는 VM이 사는 동안 고정된다. blk-mq가 루프 장치마다, binder가 프로세스마다 파일을 만든다. 사용자 빌드는 부팅 동안만 마운트하고(`init-debug.rc`) 읽지 않는다. `CONFIG_DEBUG_FS_ALLOW_NONE`이면 `debugfs_create_*`가 아무것도 만들지 않는다(`DISALLOW_MOUNT`는 파일을 그대로 만든다). binder, hv_balloon, zram, drm, blk-mq는 오류 값을 그대로 넘기고, 추적은 tracefs(`/sys/kernel/tracing`)만 쓴다.
- 루프 장치(slab 밖, "unaccounted"). 루프 장치는 만들 때 요청 128개의 풀을 한 번에 잡는다(`blk_mq_alloc_rqs`, 64 KiB 블록 하나). apexd가 64개를 둔다. `loop.hw_queue_depth=32`면 16 KiB씩, 합 약 3 MiB가 준다(계산). apexd는 받침 장치의 깊이로 `nr_requests`를 올리려다 실패하면 경고만 하고(`apexd_loop.cpp`의 `ConfigureQueueDepth`, 줄일 때만 실패를 알린다), 직접 매핑 모드에서는 pmem에 `mq`가 없어 처음부터 읽지 못한다.

### 결정

- 커널 설정: `CONFIG_DEBUG_FS_ALLOW_NONE`(디버그 커널은 `page_owner` 때문에 되돌린다).
- 게스트 명령줄(모든 호스트 공통, `guest_boot_memory_cmdline`): `slab_min_objects=1`, `loop.hw_queue_depth=32`.
- 메모리 보고: 모든 slab 캐시를 slab당 객체 수, slab당 페이지 수, `/sys/kernel/slab/<cache>/reclaim_account`의 회수 가능 여부와 함께 적고, `slab-unreclaimable` 합계 줄을 둔다. 그 경로는 `sysfs` 레이블이고 합쳐진 캐시는 링크라서, 보고 도메인에 `sysfs` `lnk_file` 읽기를 더했다.
- `CONFIG_SLAB_MERGE_DEFAULT`와 per-CPU partial 끄기는 이미 들어가 있다.

### 확인하지 못한 것

- 모두 PC에서 확인해야 한다: 콘솔의 `SLUB: ... MinObjects=1`, 보고의 `slab task_struct ... 1 1`과 `slab-unreclaimable`, `debugfs_inode_cache` 줄이 없어진 것, `/sys/module/loop/parameters/hw_queue_depth`가 32인 것, 그리고 SUnreclaim과 "unaccounted"가 dev.39보다 준 양.
- `slab_min_objects=1`의 CPU 비용. 큰 객체는 할당과 해제마다 페이지 할당기를 거친다(8 KiB를 넘는 kmalloc은 원래 그렇다). 재지 않았다.
- `kernfs_node_cache`와 범용 kmalloc의 주인. `--memory-profile` 커널의 `allocinfo` 줄이 있어야 나뉜다.

## R62. 설정 앱 하나를 연 DSA의 967 MiB: 1분 측정이 잡는 것 (NFR-1, NFR-2)

2026-11-29. 1.0.1-dev.40(이미지 `17.0.0-16373615-15.1-dev.40`)에서 설정 앱 하나를 열고 1분 뒤 `dsa memory`가 private 작업 집합 합 967 MiB를 보였다(dev.37은 950 MiB). 같은 시점의 `dsa memory snapshot`과 앱 없이 10분의 스냅숏, dev.39의 스냅숏을 읽어 몫을 나눴다. 빌드도 실행도 하지 않았고, 기기와 바탕 화면은 건드리지 않았다. **확인**은 파일과 줄로 증명된 값, **추정**은 그렇지 않은 값이다.

### 기준

| 자료 | 버전 |
|---|---|
| `dsa memory` 출력, 스냅숏의 `android/{proc-meminfo,proc-vmstat-*,kernel-memory-report,meminfo-detail,dumpsys,logcat,getprop}.txt`, `host/{memory.json,renderer-color-buffers.txt,dsa-wm.log,dsa-hostd.log}` | 1.0.1-dev.40, Windows 11, Intel Arc 내장 GPU. 입력 추적과 크기 조절 추적이 켜진 상태 |
| 비교: 앱 없이 10분 스냅숏, dev.39 스냅숏 | 1.0.1-dev.40, 1.0.1-dev.39 |
| 코드 | develop 6eb17383c, `.scratch/gfxstream`(`VkEmulatedPhysicalDeviceMemory.cpp`) |

### 결과

- 프로세스별(확인): VM 838, 창 관리자 58, 렌더러 47, 앱 창 8, 서비스 16. 앱 없이 10분은 VM 459, 창 관리자 11, 렌더러 23, 서비스 15다. 그래픽과 영상 섹션 80 MiB와 VM이 매핑한 디스크 파일 27 MiB는 VM의 공유 작업 집합이라 967에 없다(945 resident = 838 + 80 + 27).
- VM 838(확인): 쓰는 메모리 773(페이지 캐시 229, 앱 익명 216, 커널 307, 버퍼와 회수 가능한 slab 21) + 부팅 예약 62 + 돌려주지 않은 빈 메모리 3. 커널 307은 zram 저장소 66(압축 전 243), 페이지 구조 62, 회수할 수 없는 slab 77, vmalloc 44(커널 스택 17, BPF 맵 8.6, zram 슬롯 표 6.2, netvsc 5.0), 페이지 표 32, 스왑 캐시 31, per-CPU 6이고, 스왑 캐시 가운데 약 11 MiB는 앱 익명 메모리와 겹친다(합 318).
- 페이지 캐시(확인): 측정 15초 전의 트림이 491에서 144 MiB로 줄였고, 측정 때 229였다. 그 1분 동안 블록 장치에서 750 MiB를 읽었다. `Mapped`(343 MiB)가 파일 LRU(233 MiB)보다 커서, 적어도 109 MiB의 매핑은 DAX 시스템 디스크 페이지(호스트 파일 캐시)다. 그래서 프로세스별 PSS는 VM 몫보다 크고 서로 더할 수 없다. 남은 페이지 캐시가 어느 파일인지는 커널 보고에 없어 나누지 못했다(추정: `/data`의 Play 서비스와 Play 스토어 코드, APEX, 압축 erofs).
- Play 스토어(확인): 창이 보이자 에이전트가 강제 Doze를 풀고 화면을 켰고(15:47:31.6), 미뤄진 MX Player의 작업(15:47:34.6)이 Play 서비스를 거쳐 Play 스토어의 `DeveloperGroupIdInfoService`를 묶어 `com.android.vending`(15:47:35.2)과 `:background`(15:47:45.6)가 떴다. 둘은 `oom_score_adj 100`으로 약 55초 머물렀고, 스냅숏 때 캐시가 된 지 2.8초였다. 에이전트는 캐시로 30초 쉰 뒤 끝낸다(부팅 때 같은 둘이 그렇게 끝났다). 1분 측정에 둘의 약 146 MiB(PSS에서 SwapPss를 뺀 값, 익명은 약 27)가 들어간다.
- 창 관리자(확인): 창 하나가 창 크기 버퍼 33.4 MiB(텍스처 1536x1536 9.0, 스왑체인 2 x 1536x1536 18.0, 입력 추적의 마지막 프레임 사본 6.4)를 쥐고, 커밋이 30에서 89 MiB로 는다(기본 힙 22 → 42 중 DSA 자신 8 → 11, GPU-mapped 0 → 22, 직접 3 → 11). 1208x1383 창의 버퍼가 hwcomposer의 512 px 올림을 따라 1536x1536이다.
- 렌더러(확인): 커밋 186 → 217 MiB, GPU-mapped 12 → 34. 설정 앱 장치의 GPU-only 할당이 20.2 MiB다(10.2 MiB 이미지, 8 MiB, 1 MiB 둘). 모듈 데이터 36 MiB(Intel DXVA 드라이버 DLL 포함)는 앱 없이도 같다.
- 섹션(확인): SurfaceFlinger의 장치가 공유 그래픽 메모리에서 64 MiB 허가(캐시 가능한 호스트 가시 형식)를 부팅부터 쥔다. dev.39에는 이 허가가 없고 1 MiB 허가 둘뿐이다. 섹션이 17에서 80 MiB가 된 것은 영상 그림 영역이 아니라 이 허가다. 무엇이 부르는지는 증명하지 못했다(추정: SurfaceFlinger의 Skia GL이 쓰는 ANGLE의 읽기 버퍼 블록). gfxstream은 게스트에 보이는 힙을 2 GiB로 자르므로 VMA의 작은 힙 규칙(힙의 8분의 1)은 아니다.
- 로그(확인): 로거는 줄마다 덧붙이고 비울 뿐 메모리를 쥐지 않는다. 64 MiB는 진단 묶음이 파일마다 끝 64 MiB만 넣은 값이다. 창 관리자, 앱 창, 서비스 로그는 돌려 쓰지 않아 디스크가 계속 는다. 마지막 2만 줄 가운데 63%가 입력 추적, 21%가 30초마다 다시 보내는 시스템 설정 줄이다.
- 부팅(확인): Play가 있는 부팅마다 1536에서 2048, 2560, 때로 3072 MiB까지 PSI 10-16%로 커졌다가 2048로 줄었다. 더한 메모리의 페이지 구조는 VM이 끝날 때까지 남는다.

### 결정

- 코드는 바꾸지 않았다. 증명된 원인은 모두 SPEC이 정한 동작(NFR-2의 30초, NFR-1의 1분 측정, NFR-2의 1.5 GiB 시작), 창 동작 규칙에 걸리는 버퍼 크기, 또는 원인이 증명되지 않은 것(SurfaceFlinger의 64 MiB, 페이지 캐시의 파일)이다. 각각의 제안과 비용은 소유자에게 따로 올린다.
- 1분 측정은 트림 시각에 따라 페이지 캐시만 144-491 MiB로 흔들리고, 화면이 켜질 때 몰리는 다른 앱의 일을 함께 잰다. 비교는 같은 방법으로, 가능하면 1분과 3분을 함께 적는다.

### 확인하지 못한 것

- Play 스토어 두 프로세스가 실제로 30-45초 뒤 끝났는지(스냅숏 뒤의 로그가 없다).
- 창 관리자의 GPU-mapped 22 MiB가 스왑체인인지, 두 번째 창의 증가가 첫 창과 같은지.
- SurfaceFlinger의 64 MiB 허가를 부르는 호출과, 그것이 dev.40의 이미지 변경인지 호스트 변경인지.
- 페이지 캐시 229 MiB의 파일별 몫.

## R63. FLO 하나를 연 게스트의 페이지 캐시: 아무도 매핑하지 않은 254 MiB와 트림의 되읽기 (NFR-1, NFR-2)

2026-11-29. 1.0.1-dev.42에서 FLO만 열었을 때 DSA가 883 MiB였고, 게스트 페이지 캐시(272 MiB)가 가장 큰 몫이었다. 그 캐시가 무엇인지, 루프 장치가 같은 바이트를 두 번 캐시하는지, 트림이 왜 읽힐 캐시를 버리는지를 나눴다. 빌드도 실행도 하지 않았고, 기기와 바탕 화면은 건드리지 않았다. **확인**은 파일과 줄로 증명된 값, **추정**은 그렇지 않은 값이다.

### 기준

| 자료 | 버전 |
|---|---|
| 스냅숏 `.scratch/check-flo/flo-now/`의 `android/{proc-meminfo,proc-vmstat-*,kernel-memory-report,logcat}.txt`, `host/{android-console.log,memory.txt}` | 1.0.1-dev.42, 커널 `6.18.54.1-dsa`, 직접 매핑 모드 |
| 커널 원본 `drivers/block/loop.c`, `fs/erofs/data.c`, `fs/erofs/fileio.c`, `mm/filemap.c` | `linux-msft-wsl-6.18.54.1`(`.scratch/kernel-memmap-slab/src`) |
| AOSP `system/apex/apexd/apexd_loop.cpp`, `system/core/fs_mgr/fs_mgr.cpp` | `main`(R61에서 받은 것), `.scratch/branch-cleanup-2026-10-31/.../zram/fs_mgr.cpp` |
| 이미지 `fstab.dsa`, `dsa-zram-backing.rc`, `dsa-gapps.rc`, `dsa-addons.rc`, 커널 설정 `dsa/kernel/android.config` | develop d88809a1f |

### 본 것

1. 스냅숏의 때(확인). 보고는 콘솔 2450 s에 만들어졌고, FLO는 2440.7 s에 닫혔다("skplanet.musicmate closed"). 창은 2377.6 s부터 열려 있었다. 그 전 2368.8 s의 첫 실행은 4.8 s 뒤 호스트가 작업을 끝냈고(logcat 04:01:54.904 `remove-by-pid#952`, "ended task 33"), 그 AppClosed 회수의 `drop_caches`가 691에서 394 MiB로 버린 것을 3초 뒤 다시 연 FLO가 다시 읽었다. 그러므로 이 스냅숏의 페이지 캐시는 "FLO를 3분 연 상태"가 아니라 닫은 직후, AppClosed가 버린 뒤 5초 만에 다시 찬 446 MiB(2446.6 s)가 트림된 뒤의 값이다. 비교는 `measure-flo.ps1`처럼 같은 순서로 다시 재야 한다.
2. 트림의 되읽기(확인). 2410.0 s의 트림은 두 번째 실행 32초 뒤, 앱이 시작하는 중(`launch_settle` 60초 안)에 276 MiB를 가져갔고(417에서 168 MiB), 10초 안에 그 4분의 1 넘게 되읽혀 다음 트림이 60초 기다렸다. 그 전 177초 동안 블록 장치에서 1124 MiB를 읽었고 그중 239 MiB는 zram 스왑 인이다. 실행 중의 트림은 `trim_mark`를 두지 않으므로(되읽기가 실행의 한 번 읽기로 여겨진다) 목표는 160 MiB에 머물렀다. 스냅숏의 10초 vmstat 사이에도 `pgpgin` 205 MiB, `workingset_refault_file` 113 MiB(28900쪽)가 늘었다.
3. 매핑된 것(확인). `mapped-files 76 93939`: 프로세스 76개가 매핑한 페이지 캐시 92 MiB. `/data/app`의 Play 스토어, FLO, Play 서비스 apk와 odex가 약 56 MiB, `/apex`의 라이브러리와 jar가 약 25 MiB, `system_ext`의 DsaAgent와 설정이 약 11 MiB다. 같은 때 트림의 바닥은 앱이 있으면 160 MiB였으므로, 매핑된 것보다 많은 캐시를 늘 남겼다.
4. 매핑되지 않은 254 MiB(확인할 수 없었다). 커널은 매핑되지 않은 페이지 캐시에 파일 이름을 주지 않는다. `/proc/kpageflags`와 `/proc/kpagecgroup`은 페이지의 플래그와 cgroup만 준다. 파일마다 물을 수 있는 것은 `cachestat`(6.5부터, 캐시된 쪽, 더러운 쪽, 최근에 쫓겨난 쪽)와 `mincore`뿐이고, 둘 다 파일을 열어야 하며 소유자이거나 `CAP_FOWNER`가 있어야 답한다(`mm/filemap.c` 4625 `can_do_cachestat`). 이 커널 설정은 `CACHESTAT_SYSCALL`을 끄지 않는다.
5. APEX 루프 장치(확인, 두 번 캐시하지 않는다). apexd는 이미지를 `O_DIRECT`로 열고(`apexd_loop.cpp` 397), `loop.c` 516이 그 파일에 `LO_FLAGS_DIRECT_IO`를 켠다. `LOOP_CONFIGURE` 경로는 `config.info = li` 뒤에 `li.lo_flags |= LO_FLAGS_DIRECT_IO`를 해서(428-432) 플래그 자체는 넘기지 않지만, `O_DIRECT` 열기만으로 켜진다. 직접 매핑 모드의 `/system/apex`는 `dax=always` erofs이고, erofs의 `aops`에 `direct_IO`가 있어(`data.c` 413) 열기가 성공하며, 읽기는 `IS_DAX` 경로(`data.c` 399)로 호스트 페이지를 복사한다. 콘솔의 APEX 내용은 ext4다("EXT4-fs (loop2): mounted ... ro without journal"). 그러므로 APEX 파일은 루프에 마운트된 ext4 쪽에서 한 번만 캐시된다.
6. 추가 기능 이미지(확인, 해당 없음). 직접 매핑 모드에서 Google 앱은 `dax=always` 파티션으로 마운트되고(`dsa-gapps.rc`), 아니면 erofs가 파일을 `directio`로 직접 읽는다. 루프 장치를 쓰지 않는다.
7. zram의 백킹 파일(확인, 두 번 캐시한다). fs_mgr는 루프 장치에 직접 I/O를 켠다(`fs_mgr.cpp` 2019 `EnableDirectIo`). 그러나 `/data`는 `fileencryption=aes-256-xts:aes-256-hctr2`이고 `inlinecrypt` 없이 마운트된다(`fstab.dsa` 33). 커널 설정에도 `BLK_INLINE_ENCRYPTION`과 `FS_ENCRYPTION_INLINE_CRYPT`가 없다. ext4는 그런 암호화 파일의 직접 I/O를 버퍼 I/O로 돌린다(`dsa-addons.rc`가 같은 까닭으로 이미지를 `/data`에서 옮겼다). `loop.c`의 `loop_query_min_dio_size`는 직접 I/O를 못 하는 파일에서 0을 받아 `lo_can_use_dio`를 통과시키므로 sysfs의 `dio`는 1로 보인다. 숫자(추정 포함): 2103.8 s의 writeback 한 번이 32768 KiB를 썼고 zram 저장소는 71852에서 56724 KiB로 15 MiB 줄었다. 쓴 32 MiB는 그 파일의 페이지 캐시로 남아(추정) 다음 트림까지 순증 약 17 MiB다. 앱이 없는 동안(10분 뒤)에만 돌므로 FLO를 연 상태와는 상관없다. 파일은 부팅이 끝날 때 지워지고 루프 장치만 쥐므로(`dsa-zram-backing.rc` 주석) 경로로 열어 `POSIX_FADV_DONTNEED`를 할 수도 없다.
8. APEX를 직접 매핑하기(검토). 루프 장치에는 DAX가 없다. 평탄화된 APEX는 최근 Android에서 빌드 옵션이 없어졌고 블록 APEX는 microdroid용이다(둘 다 추정, 소스를 읽지 않았다). 하려면 apexd를 소스에서 고쳐 각 APEX의 내용을 직접 매핑되는 파티션에서 마운트해야 한다. 걸린 것은 매핑된 25 MiB와 매핑되지 않은 몫(4의 보고로 알게 된다)이다.
9. `/data/app`의 코드를 직접 매핑하기(검토). 쓰기 가능한 암호화 `/data`에 있고, 설치와 갱신이 실행 중에 일어난다. 호스트가 만든 읽기 전용 이미지로 옮기려면 패키지 관리자의 설치 경로를 바꿔야 한다. 걸린 것은 매핑된 56 MiB다.

### 바꾼 것

1. 메모리 보고(`dsa-channeld --page-cache-files`). 보고가 같은 바이너리를 이 모드로 띄우고, 그것이 ext4, f2fs, erofs, FAT 파일 시스템(직접 매핑, tmpfs, FUSE 제외)의 모든 정규 파일을 장치와 inode마다 한 번 열어 `cachestat`(없으면 `mincore`)으로 묻는다. 앱의 비공개 파일을 여는 것은 플랫폼 neverallow가 금하므로 이 모드만 permissive 도메인 `dsa_page_cache_files`에서 돌고(Google 기기 ID 도우미와 같은 방식), 보고만 그것을 띄운다. 보고에 `page-cache-walk`, `page-cache-not-walked`(열 수 있는 어떤 파일에도 없는 것: erofs 압축 캐시, 지워진 채 열린 파일, FUSE의 사본, 블록 장치), 마운트와 주인(패키지, APEX, 로그, system_server, zram 백킹 파일 등)별 `page-cache-group`, 파일별 `page-cache-unmapped-file`, 최근에 쫓겨난 것이 많은 `page-cache-evicted-file`, 루프 장치마다 `loop`와 `loop-backing-cached` 줄이 붙는다. DAX 파일은 `cachestat`이 DAX 항목을 그림자로 읽으므로(`mm/filemap.c` 4565, DAX를 거르지 않는다) 묻지 않는다.
2. 부팅 뒤 한 번 루프 장치 줄: "loop devices: N in use; <폴더>: X with direct I/O, Y without (...)". 백킹 파일이 `inlinecrypt` 없는 ext4/f2fs 위에 있으면 "an encrypted backing file there is read and written through the page cache whatever the flag says"를 붙인다.
3. 트림(`reclaim.rs`).
   - 앱이 있을 때의 바닥을 160에서 64 MiB로 내렸다(앱이 없을 때와 같다). 한 앱의 몫(96 MiB)까지는 매 확인의 되읽기가, 그 위는 트림의 되읽기가 목표를 올린다.
   - 트림 뒤 1분(`readback_window`) 동안 16 MiB 넘게 되읽힌 확인을 모두 센다. 트림의 절반이 돌아오면 목표는 트림이 남긴 것과 돌아온 것의 합이 된다. 4분의 1 규칙은 그대로 두었다(대기 60초에서 10분, 4분의 1이 돌아온 순간의 학습).
   - 지난 1분(또는 마지막 트림이나 실행 끝 뒤) 되읽힌 것이 트림할 양의 절반 이상이고 목표가 아직 상한 밑이면 트림하지 않고 기다린다. 로그: "the trim waits (...): N MiB of evicted page cache was read back in the last minute, at least half of the M MiB it would take ...".
   - 앱이 시작하는 1분 동안은 캐시가 1 GiB 상한을 넘지 않는 한 트림하지 않는다. 실행 뒤 첫 트림이 한 번 읽힌 것을 가져간다.
   - 창이 보이는 동안 swappiness 0, 되읽히는 트림의 대기, 앱이 닫힐 때의 회수는 그대로다.

### 기대하는 것(추정, 재지 않았다)

FLO와 Play 스토어, Play 서비스가 매핑한 페이지 캐시가 92 MiB였으므로, 바닥 64 MiB에서 1분 안에 되읽히는 것만 더해 FLO를 3분 연 뒤 페이지 캐시는 90에서 130 MiB로 본다. 스냅숏의 272 MiB보다 140에서 180 MiB 적고, 빈 페이지 보고가 돌려주므로 VM의 private 작업 집합도 그만큼 준다(883에서 약 700-740 MiB). 실행 중의 트림이 없어지고 되읽히는 트림이 다시 돌지 않으므로 트림 사이의 블록 읽기는 실행 뒤 첫 트림 다음부터 100 MiB 밑으로 본다. 매핑되지 않은 254 MiB가 FLO의 스트리밍 캐시처럼 한 번 쓰고 읽는 것이면 트림이 가져가고 돌아오지 않는다. 다시 읽히는 것이면 목표가 그것을 지킨다. 어느 쪽인지는 1의 보고가 보인다.

### 확인하지 못한 것

- 모두 PC에서: `measure-flo.ps1`의 3분 스냅숏에서 `dsa memory`의 페이지 캐시, 트림 줄의 "read from block devices", 커널 보고의 `page-cache-group`과 `page-cache-not-walked`, 부팅 뒤 "loop devices:" 줄.
- 걷기가 앱 데이터까지 여는지(permissive 도메인의 거부 기록이 `permissive=1`로 한 번씩 남는지), 몇 초 걸리는지(`page-cache-walk`의 ms).
- 바닥을 64 MiB로 내린 뒤 앱을 쓰는 동안의 끊김(되읽힘이 목표를 올리기 전 첫 트림의 비용).
- zram 백킹 파일의 이중 캐시를 없애는 `inlinecrypt`(커널 설정 셋과 fstab 마운트 옵션). fscrypt 문서는 디스크의 형식이 같다고 하지만 사용자 데이터의 암호화 경로를 바꾸는 일이라 소유자의 결정으로 남긴다.

## R64. 쉬는 게스트의 zram 저장소를 줄이는 writeback 장치: 호스트의 디스크와 부팅마다의 키 (NFR-1, NFR-2)

2026-11-29. 1.0.1-dev.42에서 FLO를 닫고 3분 뒤 앱 없이 잰 `dsa memory`에서 게스트의 "kernel and everything else" 285 MiB 가운데 가장 큰, 움직일 수 있는 몫이 zram 저장소였다(`swap 319 of 993 MiB used; zram holds 307 MiB in 69 MiB`). writeback은 이미 있었지만 그 백킹 파일은 R63이 본 대로 `/data`에 있어 쓴 것이 게스트 페이지 캐시에 한 번 더 남았다. 백킹 장치를 바꾸고 writeback을 넓히는 방법을 골랐다. 빌드도 실행도 하지 않았고, 기기와 바탕 화면은 건드리지 않았다. **확인**은 파일과 줄로 증명된 값, **추정**은 그렇지 않은 값이다.

### 기준

| 자료 | 버전 |
|---|---|
| `.scratch/flo-memory/dev42-base/`의 `closed-3min.txt`, `closed-3min/android/{logcat,meminfo-detail,proc-meminfo}.txt` | 1.0.1-dev.42, 커널 `6.18.54.1-dsa` |
| 커널 원본 `drivers/block/zram/zram_drv.c` | `linux-msft-wsl-6.18.54.1`(`.scratch/kernel-memmap-slab/src`) |
| 커널 설정 `dsa/kernel/android.config` | develop 86fb6b9af |
| 호스트 디스크 코드 `dsa/host/core/src/disk/`, `dsa/host/platform/{windows,linux,macos}/` | develop 86fb6b9af |

### 본 것

1. 저장소의 주인(확인). 같은 측정의 프로세스 줄: 목록에 든 프로세스가 압축 전 179 MiB를 스왑했고, 그중 Google Play 서비스(pid 1211, `com.google.android.gms`, 프로세스 하나)가 압축 전 55 MiB, zram 안 12 MiB, DSA 에이전트가 zram 안 5 MiB다. logcat의 `GCM: Message from`(13073줄)은 pid 1211이 찍었다. 이 빌드에서 푸시는 `.persistent`가 아니라 Play 서비스의 주 프로세스가 받는다.
2. zram이 백킹 장치에 쓰는 방식(확인). `backing_dev_store`는 블록 장치만 받는다(`zram_drv.c` 661 `S_ISBLK`). writeback은 페이지마다 bio를 만들어 `submit_bio_wait`로 하나씩 기다리고(786-795), 되읽기도 bio다(`read_from_bdev_async` 735, `zram_sync_read` 1069). 페이지 캐시를 지나지 않는다. 그러므로 백킹 장치가 파일 위 루프 장치가 아니라 블록 장치 자체이면, 쓴 것이 게스트 메모리에 남지 않는다.
3. 쓰기 예산(확인). `writeback_limit`는 4 KiB마다 1씩 줄고 0이면 `-EIO`로 멈춘다(759-762, 828-829). 디스크가 쓰기를 거부해도 `-EIO`가 올 수 있으므로(797-807), 남은 예산이 0인지로 둘을 가른다.
4. 프로세스별로 빼는 방법(확인). writeback의 `type=`은 장치 전체를 훑고 나머지 인자를 읽지 않으며(1009-1018), `page_indexes=`는 그때까지 정한 형식으로 그 범위를 훑는다(1031-1039). 형식을 먼저 정하면 범위가 읽히지 않으므로, 이 커널에서는 "idle이면서 이 범위" 같은 조합이 없다. 대신 zram 장치에서 슬롯을 읽으면 `zram_accessed`가 `ZRAM_IDLE`을 지우고 시각을 새로 한다(226-233, 2354-2356). `/proc/<pid>/pagemap`은 스왑된 페이지의 스왑 종류와 오프셋을 `CAP_SYS_ADMIN`에게만 보이고, zram0은 부팅의 첫 스왑이라 종류가 0이며 오프셋이 곧 zram 슬롯 번호다. 그래서 idle 표시 뒤에 지킬 프로세스의 슬롯을 `O_DIRECT`로 읽어 표시를 지우고 writeback한다.
5. 암호화(확인). 커널에 `CONFIG_DM_CRYPT=y`가 있다(`android.config` 182). 스왑된 페이지는 앱 메모리를 복호화한 것이다. 예전 백킹 파일은 부팅마다의 fscrypt 키(`per_boot_ref`)로 암호화된 폴더에 있었으므로, 암호화 없는 디스크로 옮기면 그 보호를 잃는다.
6. 호스트의 디스크 형식(확인). Windows 10(19041-19045)의 HCS는 `AlwaysAllowSparseFiles`를 모른다(`vm.rs` 304-308). 그래서 sparse 파일을 붙일 수 없고, 고정 VHD는 디스크 크기만큼 자리를 바로 잡는다. pstore 디스크는 4 MiB라 고정 VHD로 충분했다.

### 고른 것과 까닭

- 백킹 장치는 호스트가 붙이는 디스크 하나다. 파티션 하나(`dsa_zram_backing`)를 두고, 게스트는 sysfs의 `PARTNAME`으로 찾는다. 사용자 디스크에 파티션을 더하는 길은 기존 사용자의 파티션 표를 고쳐야 하고, 부팅마다 지울 수 없다.
- 크기는 zram0의 크기다. zram0은 부팅 때 메모리의 50%이고(`fstab.dsa`의 `zramsize=50%`), 쓴 페이지는 압축과 상관없이 4 KiB를 차지하므로 zram0 전체를 받을 수 있게 한다. 2 MiB 블록으로 올리고, 앞뒤 1 MiB는 파티션 표다. 정책은 `dsa_host_core::disk::zram_backing`에 있고, 호스트는 형식만 고른다: Windows는 동적 VHD(쓴 블록만 파일에 생긴다), Linux와 macOS는 sparse raw 파일. 호스트가 시작마다 새로 만든다. 새 파일은 파티션 표의 두 블록만 차지한다(동적 VHD 약 4.2 MiB).
- 게스트는 dm-crypt(`aes-xts-plain64`, 4 KiB 섹터, `no_read_workqueue no_write_workqueue`)를 부팅마다 `getrandom`으로 만든 64바이트 키로 깔고, 그것을 zram의 백킹 장치로 준다. 키는 커널 메모리에만 있고 부팅과 함께 사라지므로, 호스트 파일에 무엇이 남든 지난 부팅의 페이지는 읽을 수 없다. 이전의 부팅마다 키와 같은 보호다. 비용은 4 KiB마다 AES 수 마이크로초와 dm-crypt의 풀(페이지 풀 256쪽, 약 1 MiB)이다(추정).
- writeback 실행은 init이 아니라 root 도우미(`dsa-channeld --zram-writeback`, 도메인 `dsa_zram_backing`)가 한다. 디스크로 64 MiB를 쓰는 데 초 단위가 걸리므로(추정, 페이지마다 약 100 µs) init을 그동안 막지 않는다.
- 정책(`writeback.rs`): 앱이 4분 동안 없으면, 4분 동안 아무도 쓰지 않은 페이지를, 저장소가 16 MiB 위인 동안 30초마다, 그 뒤 10분마다, 한 번에 64 MiB까지 쓴다. 한 번에 1 MiB도 못 쓴 실행 뒤에는 기다림을 두 배로 늘린다(10분까지). 직전 실행이 쓴 것의 절반(최소 4 MiB)이 되읽히면 나이를 두 배로(30분까지), 10분 동안 되읽힘이 4 MiB 밑이면 반으로 줄인다. 예산은 부팅 2 GiB, 하루 4 GiB다. 앱 작업이 하나라도 있으면(시작 중이거나 보이는 창) 쓰지 않는다.
- 지키는 프로세스는 Google Play 서비스다(`com.google.android.gms`와 그 `.`·`:` 하위 이름). 푸시 하나가 한 시간 쉰 Play 서비스를 깨울 때 그 페이지가 디스크에 있으면 페이지마다 약 100-150 µs(가상 디스크 왕복과 복호화, 추정), zram이면 약 3-5 µs(LZ4 풀기, 추정)다. 푸시 처리가 2,000쪽을 건드리면 0.2-0.3초 늦는다(추정). zram의 표시는 나이 하나뿐이라 "Play 서비스가 한 시간에 한 번 쓰는 페이지"를 따로 고를 수 없으므로 Play 서비스 전체를 남긴다. DSA 에이전트는 30초마다 일하므로 쓰는 페이지가 4분 나이에 이르지 않아 남기지 않았다(zram 5 MiB를 아낀다).

### 기대하는 것(추정, 재지 않았다)

- 저장소: 69 MiB 가운데 Play 서비스 12 MiB가 남고, 나머지 57 MiB(압축 전 252 MiB) 가운데 4분 안에 쓰인 것만 남는다. 앱 없이 10분이면 14-20 MiB로 본다. 저장소의 줄어듦 약 50-55 MiB에서 dm-crypt 풀 약 1 MiB와 zram 비트맵 32 KiB(1 GiB에 1비트/4 KiB)를 빼면 DSA 전체가 약 49-54 MiB 준다. 빈 페이지 보고가 그만큼 돌려준다.
- 페이지 캐시: writeback이 쓴 것이 남지 않는다(R63의 32 MiB 쓰기에 15 MiB만 준 일이 없다).
- 쓰기 양: 앱을 닫은 뒤 첫 몇 분에 약 230 MiB(57 MiB에서 4 MiB 남기기, 압축 전 252 MiB의 약 93%), 그 뒤 쉬는 한 시간마다 새로 식은 것만(수에서 수십 MiB). 정책상 상한은 쉬는 한 시간 384 MiB(10분마다 64 MiB), 하루 4 GiB(1년 최대 1.4 TiB, 1 TB 소비자 SSD 정격 600 TBW의 약 0.2%/년).

### 확인하지 못한 것

- 모두 PC와 CI에서: dm-crypt를 쓰는 SELinux 규칙이 플랫폼의 neverallow에 걸리지 않는지(secilc가 이미지 빌드에서 본다), Hyper-V가 이 동적 VHD를 붙이는지, ueventd가 `dm-N`을 `dm_device`로 만드는지, 실제 되읽기 시간(도우미 줄의 "µs each on average"), 저장소와 DSA 전체의 숫자.

## R65. 기본 번역기에서 SQLCipher 데이터베이스가 "file is not a database"로 열리지 않던 까닭 (FR-25)

2026-11-30. 이슈 #1076의 두 번째 보고. Endless Nightmare(`endless.nightmare.horror.scary.free.android` 1.1.9, arm64-v8a만, Unity 2021.3, il2cpp)가 기본 번역기 Digitalis 17-abefbe2b1600에서 스플래시 뒤 검은 화면에 머문다. 소유자 PC의 1.0.1-dev.50/51에서 재현했다. 이 절의 분석은 그 logcat과 번역기 원본만 읽었다. 빌드도 실행도 하지 않았다.

### 기준

| 자료 | 버전 |
|---|---|
| logcat `logcat_game_clean.txt`, `en-logcat.txt`(소유자 PC) | 1.0.1-dev.50/51, Android 17 x86_64 이미지 |
| Digitalis `platform_frameworks_libs_binary_translation` | android17 `abefbe2b1600`, android16 `8ab8e93225ce`(둘 다 잠금 파일의 고정 커밋), 2026-11-30의 각 브랜치 끝 `5d66dd11`, `246557a3` |
| 비교 기준 | ARM ARM의 SHA512H, SHA512H2, SHA512SU0, SHA512SU1 의사코드, QEMU `target/arm/tcg/crypto_helper.c`의 같은 도우미, Linux `arch/arm64/crypto/sha512-ce-core.S`, FIPS 180-4 |

### 로그가 말한 것

- 게임은 `Config_Lock.db`를 SQLCipher 비밀번호와 함께 연다(`GetSqlConnection` 여섯 번). 약 10초 뒤 `SQLiteException: file is not a database`(`SqlCipher4Unity3D.SQLite3.Prepare2`). 10초는 SQLCipher 4의 PBKDF2-HMAC-SHA512 256000회를 번역해서 돌린 시간에 맞는다. 키 유도는 끝까지 돌고, 결과가 틀렸다는 뜻이다.
- `libsqlcipher.so`를 여는 동안(`DlOpen ENTER`부터 `EXIT 84ms`까지) 두 명령이 번역 대신 인터프리터로 갔다: `JIT break #8 insn=0xcec08000`(`sha512su0 v0.2d, v0.2d`), `JIT break #9 insn=0xd53be040`(`mrs x0, cntvct_el0`). 라이브러리에 든 OpenSSL의 CPU 기능 조사가 바로 이 둘을 실행한다. OpenSSL은 SHA-512 명령을 `AT_HWCAP`으로 묻지 않고 하나를 실행해 보고(`_armv8_sha512_probe`), SIGILL이 나지 않으면 쓴다. 번역기는 `HWCAP_SHA512`를 알리지 않지만 명령은 실행하므로, OpenSSL은 SHA-512를 이 명령으로 계산한다.
- 그래서 2026-11-30의 두 실험(SHA1, SHA2 hwcap을 숨긴 번역기, 암호 hwcap을 모두 숨긴 번역기)에서 결과가 같았다. 숨긴 비트는 SHA-512 경로와 무관하다.

### 인터프리터의 SHA-512

- 이 명령은 인터프리터만 실행한다. lite 번역기는 디코더에 없어 인터프리터로 넘기고(`JIT break`), heavy optimizer의 `Sha512`는 `UndefinedReturningVoid()`다.
- `cpu_emulation/interpreter/arm64/interpreter.h`(android16 트리는 `interpreter/arm64/interpreter.h`) 2554행부터:
  - SHA512H: `e = m[0]`이어야 할 자리에서 Vm의 낮은 레인을 쓰고(의사코드는 높은 레인 `Y<127:64>`), 두 번째 라운드를 계산하지 않고 `out[1] = d[0] + tmp`, `out[0] = tmp`를 쓴다.
  - SHA512H2: Σ0의 인자가 `n[0]`이고(의사코드는 `Y<63:0>` = `m[0]`), Maj의 인자도 레인이 다르다.
  - SHA512SU0, SHA512SU1은 의사코드와 같다. 디코더의 레지스터 번호도 맞다.
- 두 브랜치의 끝(`5d66dd11`, `246557a3`)도 같은 코드다. 업스트림은 아직 고치지 않았다.
- 같은 파일의 SHA-1(SHA1C/P/M, SHA1H, SHA1SU0/1)과 SHA-256(SHA256H/H2, SU0/1)은 의사코드와 대조해 맞았다.

### 확인한 방법

- 모델(`.scratch/sqlcipher/kat/sha512_ce_model.py`): 네 명령을 두 가지로(고정 커밋의 식, 의사코드의 식) 만들고, 커널의 `sha512-ce-core.S` 순서(EXT, ADD와 네 명령, 라운드 둘씩 40번)로 SHA-512를 계산해 `hashlib`과 비교했다. 길이 0, 3, 111, 112, 380바이트에서 의사코드 식은 모두 맞고 고정 커밋의 식은 모두 틀렸다.
- 그러므로 OpenSSL의 SHA-512, HMAC-SHA512, PBKDF2-HMAC-SHA512가 모두 틀리고, SQLCipher 4의 키가 틀려 첫 페이지의 HMAC이 맞지 않는다. 그 결과가 "file is not a database"다. 데이터베이스 파일 자체나 관리 코드가 넘긴 키를 의심할 근거는 로그에 없다(경로와 비밀번호는 Unity 로그에 그대로 나온다).

### 결정과 한 것

- 번역기에 DSA의 패치를 적용하는 길을 만들었다(`dsa/guest/arm-translation/patches/<project>/<android>/`, `apply-patches.py`). 패키지 버전은 패치의 해시를 붙여 `17-abefbe2b1600-dsa<8자리>`가 되고, 릴리스는 그 이름의 Translator build 아티팩트만 가져간다.
- 패치 0001은 SHA512H, SHA512H2를 의사코드(QEMU와 같은 식)로 바꾸고, 인터프리터 호스트 테스트에 명령마다의 골든 값과 SHA-512("abc") 한 블록을 네 명령으로 계산하는 테스트를 더한다.
- 패치 0002는 Digitalis의 디버그 줄 `BAD proxy PRE-EXTRACT`에 호스트 함수의 심볼과 라이브러리를 붙인다. 이 줄은 예외 0.02초 뒤부터 두 함수에서 수천 번 나왔다(첫 인자가 포인터로 선언된 프록시 함수에 x0 = 0x1). 주소만으로는 어떤 함수인지 알 수 없었다. 예외 뒤의 오류 처리 경로에서 나오는 것으로 보이며, 키가 맞으면 사라지는지는 PC에서 본다.
- ARM probe가 SHA-1, SHA-256, SHA-512(명령과 정수 코드), HMAC-SHA512, PBKDF2-HMAC-SHA512(4096회), AES-256-CBC 암복호화를 알려진 답과 비교하고, 부팅 검사가 틀린 답을 실패로 센다. 기대값은 x86_64의 `hashlib`, `hmac`, FIPS 180-4와 FIPS 197의 예, NIST SP 800-38A의 CBC-AES256 벡터다. probe의 명령 순서는 `.scratch/sqlcipher/kat/probe_model.py`로 그 값들과 맞춰 보았다.

### 확인하지 못한 것

- 모두 CI와 PC에서: 두 버전의 Translator build(패치 적용, 빌드, `berberis_arm64_host_tests`), probe의 컴파일(`.arch_extension`이 든 인라인 asm)과 부팅 검사, 게임이 메뉴까지 가는지, `BAD proxy` 줄이 사라지는지, 다른 ARM 앱과 게임.

## R66. Play Integrity가 세 판정을 모두 주지 않는 까닭과 정당한 길 (FR-32, FR-35)

2026-12-04. 측정은 소유자 PC의 개발 빌드(develop `d4e90ea45` 직전, Android 17 x86_64, LiteGapps core, Play 서비스 26.x)에서 했고, 소스와 문서 조사는 같은 날 읽기만 했다.

### 측정한 것

- Play Integrity API Checker(`gr.nikolasspyr.integritycheck`, Play에서 설치): MEETS_BASIC_INTEGRITY, MEETS_DEVICE_INTEGRITY, MEETS_STRONG_INTEGRITY 모두 실패.
- 게스트 속성: `remote_provisioning.tee.rkp_only=1`, `remote_provisioning.hostname=preprod-remoteprovisioning.googleapis.com`, `ro.boot.verifiedbootstate=orange`, `ro.boot.vbmeta.device_state=unlocked`, `ro.build.type=user`.
- 로그: keystore2 `remote_provisioning.rs:117 Failed to get rkpd key ... HTTP error status encountered: 444`, Finsky `Integrity key attestation record generation failed ... KeyStoreException: 26 ... Trying to get attestation key from RKPD`.

### 찾은 것

- **키 생성이 실패하는 직접 원인은 `rkp_only=1`이다.** keystore2(`system/security` `keystore2/src/remote_provisioning.rs`, main과 android16-release가 같다)는 증명이 붙은 앱 키를 만들 때 RKPD에 증명 키를 묻는다. 실패하면 `rkp_only`가 참일 때 오류(`OUT_OF_KEYS_PERMANENT_ERROR`, 26)를 돌려주고, 거짓이면 증명 키 없이 KeyMint에 넘겨 KeyMint 자신의 배치 키로 서명하게 한다. 이 두 속성은 Cuttlefish `shared/device.mk`의 `PRODUCT_PRODUCT_PROPERTIES`에서 그대로 들어온다. `dsa/guest/`는 이를 다루지 않는다.
- 그래서 지금은 Play 스토어뿐 아니라 `setAttestationChallenge`로 키를 만드는 모든 앱의 키 생성이 실패한다. 판정과 별개인 결함이다.
- **444는 "등록되지 않은 기기"다.** RKPD(`packages/modules/RemoteKeyProvisioning` `RkpdException.java`)가 444를 `DEVICE_NOT_REGISTERED`로 바꾸고 다시 시도하지 않는다. 서버는 공장에서 기기의 `UDS_pub`를 올렸거나 심사받은 OEM CA가 인증한 기기만 받는다(`hardware/interfaces/security/rkp/README.md`). nonsecure TA는 DICE 사슬을 기기 안에서 스스로 만들므로(`ta/rpc.rs`), 운영 서버로 바꿔도 받을 수 없다.
- **`rkp_only=0`이면 키 생성은 성공한다.** nonsecure TA(`security/keymint/aidl/default/ta/attest.rs`)는 AOSP 소프트웨어 증명 키와 사슬(`Android Keystore Software Attestation Root`)을 가진다. 증명서의 RootOfTrust는 `hal/lib.rs`가 속성에서 채우므로 지금처럼 잠금 해제, `Unverified`로 사실대로 나간다. VTS는 `rkp_only`를 기기의 선택으로 다루고(`AttestKeyTest.cpp`), IRPC 선언은 vendor API 33 이상에서 요구하므로(`KeyMintTest.cpp`) 그대로 둔다.
- **그래도 판정은 바뀌지 않는다.** Play Integrity 문서(developer.android.com `google/play/integrity/verdicts`, `improvements`)는 Android 13 이상에서 BASIC도 "증명의 신뢰 루트가 Google이 준 것"을 요구한다고 적는다. DEVICE는 인증된 제조사 이미지와 하드웨어 기반의 긍정적 검증 부팅을, STRONG은 그에 더해 1년 안의 보안 패치를 요구한다. AOSP 소프트웨어 루트는 Google 루트가 아니고, DSA에는 Google이 넣은 하드웨어 키가 없다. 부트로더 잠금 해제와 `orange`는 BASIC을 떨어뜨리는 조건이 아니다.
- 언락으로 보고하는 까닭: 게스트에는 부트로더가 없고, `make-image.py`가 `androidboot.verifiedbootstate=orange`와 `androidboot.vbmeta.device_state=unlocked`를 명령줄에 넣는다. SystemUI가 없어 adb 키 승인 창을 띄울 수 없으므로 `ro.adb.secure=0`을 쓰는데, user 빌드의 adbd는 언락일 때만 이를 따르기 때문이다.

### 정당한 길과 판정 변화

| 길 | 얻는 것 | 판정 변화 | 비용 |
|---|---|---|---|
| `rkp_only=0`, 배치 키로 소프트웨어 증명 | 증명을 요청하는 키 생성이 모든 앱에서 성공 | 없음(확신 85% 정도) | product 속성 하나, Android 16과 17 둘 다 |
| DSA 자체 AVB 키로 검증하고 `yellow`, `locked` 보고 | 증명 내용이 더 정확 | 없음 | 호스트의 AVB 검증, adb 인증 방식 다시 설계 |
| 미인증 기기 등록(`g.co/AndroidDeviceRegistration`, 2026-12-04 살아 있음) | Google 로그인 차단을 피할 길 | 없음 | 사용자 안내 |
| GMS 인증, Google과 가상 환경 라벨 협의 | 공개된 길 없음 | 알 수 없음 | Google 앱을 싣지 않는다는 제약과 부딪침, 대외 결정 |

Google의 가상 환경용 라벨 MEETS_VIRTUAL_INTEGRITY는 지금 Google Play Games on PC에만 있다. Android Emulator의 Play 이미지도 문서상 빈 판정의 예다.

인증 기기 지문 위장, 유출되었거나 남의 keybox, GMS 후킹과 숨기기, PIF나 TrickyStore 같은 모듈은 Google의 검사를 속이거나 다른 회사의 키를 쓰므로 후보에서 뺐다.

### 결정

- 정당한 방법으로 DSA가 Play Integrity 라벨을 받을 길은 지금 없다. 이것을 사용자에게 사실대로 알린다.
- 키 생성 실패는 고칠 결함이다. `rkp_only=0`은 새 동작이므로 SPEC 항목을 먼저 정한다(소유자 결정 대기).

### 확인하지 못한 것

- `rkp_only=0`에서 실제로 키 생성이 성공하는지, 실패할 때마다 RKPD를 거치는 지연(감시 시간 1000 ms)이 얼마인지, `remote_provisioning.hostname`을 비우면 RKPD가 서버를 부르지 않는지.
- 소프트웨어 루트 사슬을 받은 Play 서비스가 실제로 BASIC을 주지 않는지(문서로만 판단).
- ChromeOS ARCVM과 Microsoft WSA(GMS를 따로 넣은 경우)의 판정. 공개 출처를 찾지 못했다.
- 은행 앱과 게임이 요구하는 판정. 공식 목록이 없다. Google Wallet 매장 결제는 잠금 해제나 미인증 기기에서 동작하지 않는다고 도움말이 적는다.

## R67. polkit이 인증한 관리자 계정을 어디에 남기는가 (FR-34)

2026-12-06. polkit의 소스를 웹에서 읽기만 했다(내려받거나 복제하지 않았다).

### 확인한 버전과 방법

- 저장소: `github.com/polkit-org/polkit`(예전 `gitlab.freedesktop.org/polkit/polkit`).
- 읽은 태그: 0.105, 0.120, 121, 124, 125, 126, 그리고 2026-12-06의 `main`.
- 읽은 파일: `src/polkitbackend/polkitbackendinteractiveauthority.c`(인증 결과 처리), `src/polkitbackend/polkitbackendauthority.c`(로그 함수, 121, 126, `main`), `polkitbackendauthority.h`(로그 수준, `main`).
- 방법: `raw.githubusercontent.com/polkit-org/polkit/<태그>/...`의 파일을 열어 해당 함수를 읽었다. 원문에 줄 번호가 없어 함수 이름으로 적는다.

### 찾은 것

- **polkitd는 인증한 계정을 시스템 로그에 남긴다.** `check_authorization_challenge_cb()`가 인증에 성공하면 `"Operator of %s successfully authenticated as %s to gain ONE-SHOT authorization for action %s for %s [%s] (owned by %s)"`를 남긴다(보관하는 권한이면 `TEMPORARY`). 두 번째 `%s`는 `authenticated_identity`다. 인증 에이전트가 `AuthenticationAgentResponse`로 알려 주고, polkitd가 그 요청에 허용된 계정 목록과 맞춰 본 계정, 곧 암호를 넣은 관리자다. 실패하면 `"Operator of %s FAILED to authenticate ..."`를 남기고, 이 줄에는 계정이 없다.
- **문구는 확인한 모든 버전에서 같다.** 0.105, 0.120, 121, 124, 125, 126, `main` 모두 위 문구가 있다.
- **어디에 쓰는가.** `polkit_backend_authority_log()`가 `syslog()`로 쓴다. `openlog("polkitd", LOG_PID, LOG_AUTHPRIV)`로 연 뒤이므로 식별자는 `polkitd`, 시설은 `authpriv`다. journald가 있는 배포판에서는 syslog 소켓을 거쳐 저널에도 들어간다(코드에 저널 API 호출은 없다). 121은 수준 없이 늘 `LOG_NOTICE`로 쓴다. 125와 126은 성공과 실패 모두 `LOG_LEVEL_NOTICE`이고 기본 문턱도 NOTICE라 기본 설정에서 남는다.
- **`main`에서는 기본으로 남지 않는다.** `main`은 성공 줄을 `LOG_LEVEL_INFO`로 낮췄고 기본 문턱은 `LOG_LEVEL_NOTICE`라, 성공 줄은 버려지고 실패 줄만 남는다. root가 `org.freedesktop.LogControl1`의 `LogLevel`을 `info`로 올리면 남는다(126부터 있는 속성). 126 다음 릴리스부터 해당할 것으로 보인다.
- **프로그램은 그 계정을 받지 못한다.** `CheckAuthorization`의 응답 `(bba{ss})` 세부에는 `polkit.dismissed`, `polkit.retains_authorization_after_challenge`, `polkit.temporary_authorization_id`, `polkit.result`만 들어가고 인증한 계정은 없다. `EnumerateTemporaryAuthorizations`도 `main`이 안에 두는 `administrator_identity`를 돌려주지 않는다.
- **관리자 identity 목록을 묻는 API도 없다.** `org.freedesktop.PolicyKit1.Authority`의 메서드(126, `main`) 가운데 `addAdminRule`의 결과를 돌려주는 것은 없다. 그 목록은 인증할 때 세션의 인증 에이전트에게 `BeginAuthentication`의 인자로만 간다.

### DSA가 하는 것

- 세션 사용자가 polkit의 관리자 identity이면 DSA의 두 번째 동작 `io.github.thisisthepy.DSA.root-owner`(`auth_self`)로 묻는다. 본인 인증 하나로 권한과 주인을 함께 확인하고, 세션 사용자를 승인자로 기록한다.
- 관리자 identity인지는 polkit처럼 규칙 파일(`/etc/polkit-1/rules.d`, `/usr/share/polkit-1/rules.d`, 같은 이름이면 `/etc` 먼저)을 이름 순서로 읽어 판단한다. 0.105는 `/etc/polkit-1/localauthority.conf.d`의 `AdminIdentities`를 쓴다. 첫 `addAdminRule`이 문자열 목록을 그대로 돌려줄 때만 답으로 삼는다. 조건이 있는 규칙처럼 확실히 읽을 수 없으면 관리자가 아닌 것으로 다룬다. 그러면 창이 하나 더 뜰 뿐, 덜 뜨지는 않는다.
- 관리자가 아니면 `auth_admin`(`io.github.thisisthepy.DSA.root-elevation`)을 묻고, 이어서 같은 `auth_self` 동작으로 주인 확인을 묻는다. 누가 인증했는지는 알 수 없으므로 DSA 로그에 그 시각과 polkit 동작 이름을 남긴다. 관리자는 같은 시각의 `polkitd` 줄(`journalctl -t polkitd` 또는 `/var/log/auth.log`, `/var/log/secure`)에서 계정을 찾는다.

### 확인하지 못한 것

- 실제 Linux 데스크톱(GNOME, KDE의 polkit 에이전트)에서 `auth_self` 창과 `auth_admin` 창이 뜨는 모습과 로그 줄. 이 머신은 Windows라 실행하지 않았다.
- `authentication_agent_response` 처리부의 세부(호출자가 root인지 보는 것, 계정 목록과 맞추는 것)는 웹 읽기 도구가 요약한 내용이고, 원문을 한 줄씩 옮겨 적지는 않았다.
- 0.105, 0.120, 124의 `polkitbackendauthority.c`는 열지 않아 syslog 수준을 확인하지 않았다.
- `main`처럼 성공 줄을 INFO로 남기는 polkit에서 DSA가 할 일(사용자 안내, 또는 다른 방법)은 정하지 않았다. 소유자의 결정이 필요하다.

## R68. 긱벤치 7 기준 수치: 소유자 PC의 Windows와 DSA (NFR-10)

2026-12-06. 프로세서 정책(NFR-10)을 바꾸기 전과 뒤를 비교하려고 남기는 기준 수치다. 같은 PC에서 Windows용 긱벤치 7과 DSA 안의 Android용 긱벤치 7을 돌렸다.

### 환경

- PC: Samsung NT960XGP-G72AG, Intel Core Ultra 7 155H(Meteor Lake, 성능 코어 6개와 효율 코어 10개, 16코어 22스레드), DDR5 5586 MT/s 31.51 GB, Windows 11 Pro 26300, 전원 계획 "SAMSUNG MODE".
- Windows: 긱벤치 7.1.0 for Windows AVX2. 결과 `https://browser.geekbench.com/v7/cpu/1033564`(2026-12-06 01:38 UTC 올림).
- DSA: 1.1.1-dev.76, Android 17 x86_64, 긱벤치 7.1.0 for Android AVX2. 가상 프로세서 4개(긱벤치가 "1 Processor, 2 Cores, 4 Threads"로 보임), 기본 주파수 3.00 GHz로 보임, 메모리 28.4 GB로 보임. 결과는 올리지 않았고 화면에서 옮겨 적었다. 측정 동안 호스트는 입력이 없을 때 VM의 프로세서를 Windows의 판단에 맡겼다(호스트 로그 `power: ... as any program`).

### CPU 점수

| 항목 | Windows 싱글 | DSA 싱글 | Windows 멀티 | DSA 멀티 |
|---|---|---|---|---|
| 종합 | 1203 | 1145 | 6663 | 3070 |
| File Compression | 1157 | 1180 | 5414 | 3460 |
| Navigation | 1111 | 1106 | | |
| HTML5 Browser | 1004 | 1259 | | |
| PDF Viewer | 1329 | 1447 | | |
| Photo Library | 1294 | 1123 | 6535 | 3116 |
| Clang | 1051 | 1062 | 7318 | 2474 |
| Text Processing | 1161 | 1018 | 8751 | 2899 |
| Asset Compression | 1444 | 1221 | 7630 | 4105 |
| HDR | 1133 | 758 | 5309 | 2225 |
| Photo Editor | 1331 | 685 | 6059 | 3547 |
| Ray Tracer | 1104 | 985 | 6986 | 3151 |
| Structure from Motion | 1422 | 1366 | | |
| Game Physics | 1458 | 1435 | | |
| Video Encoder | 1017 | 1324 | | |
| Audio Encoder | 1359 | 1326 | | |
| Video Player | 1031 | 1408 | | |

긱벤치 7의 멀티코어는 위 여덟 항목만 잰다.

### GPU 점수

- Windows: 26803(Vulkan, `Intel(R) Arc(TM) Graphics`). 결과 `https://browser.geekbench.com/v7/gpu/473442`(2026-12-06 01:43 UTC 올림). 항목별: Background Blur 28866, Face Tracking 22815, Super Resolution 41997, Horizon Detection 25654, Photo Filter 30839, Video Filter 23123, RAW 27771, Feature Matching 29121, Path Tracer 27867, Particle Physics 40607, Fluid Simulation 11076.
- DSA: 21787(Vulkan, 게스트의 원격 Vulkan이 같은 Arc에서 돈다). Windows의 81%다. 항목별(괄호는 Windows 대비): Background Blur 21016(73%), Face Tracking 17070(75%), Super Resolution 33567(80%), Horizon Detection 19594(76%), Photo Filter 25076(81%), Video Filter 21966(95%), RAW 20425(74%), Feature Matching 25680(88%), Path Tracer 24608(88%), Particle Physics 32518(80%), Fluid Simulation 9627(87%).
- 같은 GPU와 같은 드라이버에서 19%가 빠진다. 원격 경로의 비용으로 보인다. 그림을 GPU에 올리고 결과를 다시 읽는 항목(Background Blur, RAW, Face Tracking, Horizon Detection)이 73~76%로 가장 많이 빠지고, GPU 안에서 오래 계산하는 항목(Video Filter, Path Tracer, Feature Matching, Fluid Simulation)은 87~95%다. 그래서 손실의 큰 몫은 게스트와 호스트 사이의 버퍼 전송과 제출, 기다림의 왕복에 있는 것으로 읽는다. 측정이 아니라 항목의 성격에서 끌어낸 판단이다.

### 읽은 것

- 멀티코어는 DSA가 Windows의 46%다. 스레드가 22개 대 4개이므로 이 차이는 프로세서 수에서 온다.
- 싱글코어 종합은 DSA가 Windows의 95%다. 항목마다 위아래로 갈린다. HTML5 Browser, Video Player, Video Encoder, PDF Viewer는 DSA가 높고, Photo Editor(51%), HDR(67%), Photo Library(87%)는 크게 낮다. 같은 항목도 Android판과 Windows판은 컴파일러와 라이브러리가 달라 1:1로 비교되지 않는다. 그래서 비교는 DSA의 전과 뒤(같은 Android판)를 기준으로 하고, Windows 수치는 상한의 참고로 쓴다.
- 싱글코어에서 크게 낮은 항목이 VM의 프로세서가 효율 코어로 간 탓인지는 확인하지 않았다. NFR-10 구현 뒤 같은 측정을 하면서 프로세스의 전원 제한 상태와 스레드가 돈 코어를 함께 기록한다.

### 확인하지 못한 것

- DSA 결과를 긱벤치 서버에 올리지 않아, 화면에서 옮긴 값만 있다.
- 측정은 한 번씩이다. 편차는 재지 않았다.

## R69. 그래픽 공유 메모리를 쓰는 만큼 늘리고 줄이기: Windows가 허락하는 것 (PR-7, NFR-1, NFR-2)

**질문.** 2026-12-06 소유자 결정(PR-7 그래픽 경로의 "메모리" 항목)은 그래픽 메모리 영역에 고정 상한을 두지 않고, 앱이 놓은 조각의 물리 페이지와 커밋을 VM이 도는 동안 호스트에 돌려주라고 한다. 그런데 R42 "측정: 섹션의 이름과 커밋"의 4에서 본 대로 페이지 파일 기반 섹션의 뷰는 `VirtualFree(MEM_DECOMMIT)`을 거절하고, 커밋은 섹션이 닫힐 때만 돌아온다. HCS `SharedMemory` 영역의 게스트 주소 범위도 VM을 만들 때 정해진다. 실행 중인 VM에 메모리를 붙이고 떼는 길이 Windows에 있는가, 있다면 무엇으로 하는가.

**기준.** 문서와 소스만 읽었다(2026-12-06). 이 PC에서 빌드하거나 VM을 띄우지 않았다. 읽은 것:

| 자료 | 어디서 | 본 것 |
|---|---|---|
| HCS 스키마 참조 `SchemaReference.md` | MicrosoftDocs/Virtualization-Documentation, `virtualization/api/hcs` | `ModifySettingRequest`(`ResourcePath`, `RequestType` Add/Remove/Update, `Settings`), `FlexibleIoDevice`(`EmulatorId`, `HostingModel`, `Configuration`, 2.1), `FlexibleIoDeviceHostingModel`(`Internal`, `External`), `VirtualMachineMemory`의 `HighMmioBaseInMB`, `HighMmioGapInMB`(2.3) |
| HDV API 참조 `Reference/hdv/*.md` | 같은 저장소 | `HdvInitializeDeviceHost`, `HdvCreateDeviceInstance`, `HdvCreateSectionBackedMmioRange`, `HdvDestroySectionBackedMmioRange`, `HDV_PCI_DEVICE_INTERFACE`, `HdvPciDeviceGetDetails`(`ProbedBars`), `HdvPciReadInterceptedMemory` |
| hcsshim `internal/hcs/resourcepaths/virtualmachine.go` | microsoft/hcsshim `main` | `SharedMemoryRegionResourcePath = "VirtualMachine/Devices/SharedMemory/Regions"`, `FlexibleIovResourceFormat = "VirtualMachine/Devices/FlexibleIov/%s"`. 앞의 것은 정의만 있고 저장소 어디서도 쓰지 않는다(코드 검색) |
| WSL `src/windows/common/DeviceHostProxy.{h,cpp}` | microsoft/WSL `master` | virtio-fs, virtio-net, virtio-pmem 장치를 `FlexibleIov`(`ExternalRestricted`)로 붙이고, 장치 호스트의 `CreateSectionBackedMmioRange`, `DestroySectionBackedMmioRange` 요청을 VM 작업자의 `IVmFiovGuestMmioMappings`로 넘긴다. 장치 제거는 "best effort since not all versions of Windows support it"라고 적혀 있다 |
| Win32 DevNotes `ivmfiovguestmmiomappings-*.md` | MicrosoftDocs/win32 | 같은 두 호출이 FlexibleIov 장치의 BAR에 섹션을 붙이고 뗀다 |
| jlagedo/hyperv-virtiofs `docs/hotplug-spike.md`, `docs/hdv-proxy-abi.md` | GitHub, 2026-06-02 결론 | 실행 중인 VM에 `FlexibleIov` 장치를 `HcsModifyComputeSystem` Add로 더하는 것은 된다. Remove는 그 Windows 판에서 `ERROR_NOT_SUPPORTED`다. 한 VM에 장치 호스트는 하나만 등록된다(둘째는 `0xC0370030`). 게스트에서 장치는 VMBus의 가상 PCI(`hv_vmbus`, `pci-hyperv`)로 보인다 |
| rderaison/bromure `win/gpu/spike/hdv-spike.c`, `make-doc.py`, `WINDOWS_BROWSER_PLAN.md` | GitHub | 배포되는 Windows 제품이 같은 방식을 쓴다: 문서에 `Devices.FlexibleIov.{instance}: {EmulatorId, HostingModel: "External"}`, `HcsCreateComputeSystem`과 시작 사이에 `HdvInitializeDeviceHost`(VM마다 한 번)와 `HdvCreateDeviceInstance`, 게스트는 `pci-hyperv`로 장치를 본다. `ExternalRestricted`는 Initialize가 실패하고 `Internal`은 등록된 COM 에뮬레이터를 요구한다고 적었다 |
| windows-sys 0.61 `Win32::System::Hypervisor` | crates.io 원본 | Hdv 함수가 `vmdevicehost.dll`에 있고, `HdvMmioMappingFlagWriteable = 1`, `HdvMmioMappingFlagNone = 0`이다 |
| DSA 커널 설정 | `dsa/kernel/dxg.config`, `build.sh` | x86_64와 arm64 빌드 모두에 `CONFIG_PCI_HYPERV=y`가 이미 있다(dxg 조각) |

### 찾은 것

1. 섹션의 커밋은 섹션이 닫혀야 돌아온다. R42에서 잰 대로 뷰의 `MEM_DECOMMIT`은 거절되고 `DiscardVirtualMemory`는 물리 페이지만 돌려준다. 그래서 섹션 하나를 영역으로 쓰는 한, 커밋은 그 섹션이 닫히는 VM 정지까지 최고 수위로 남는다. 커밋을 돌려주려면 조각마다 섹션이 따로 있어야 하고, 그 섹션을 VM에서 뗄 수 있어야 한다.
2. `SharedMemory` 영역은 실행 중에 붙이거나 떼는 길이 확인되지 않는다. 스키마에 Add/Remove가 있고 hcsshim에 경로 상수가 있지만 그 경로를 쓰는 코드가 공개된 어디에도 없다. R42 1의 3에 적은 LookingGlass 실험은 실행 중인 VM에 영역 더하기가 `0x80070032`(ERROR_NOT_SUPPORTED)로 실패했다. 이 길은 쓰지 않는다.
3. 실행 중에 섹션을 붙이고 떼는 공개 API가 있다. HDV의 `HdvCreateSectionBackedMmioRange(장치, BAR, BAR 안 페이지 위치, 페이지 수, 쓰기 허용 여부, 섹션 핸들, 섹션 안 위치)`와 `HdvDestroySectionBackedMmioRange(장치, BAR, 페이지 위치)`다. 문서는 "Maps a section into device MMIO space, so that accesses to those addresses are backed by the section"이라고 적는다. WSL이 virtio-fs의 DAX 창과 virtio-pmem을 바로 이것으로 한다. 섹션이 붙지 않은 BAR 부분에 게스트가 닿으면 장치의 `ReadInterceptedMemory`, `WriteInterceptedMemory` 콜백으로 온다. 곧 커밋되지 않은 페이지가 게스트에 보이는 일이 없다.
4. 장치는 VM을 만들 때 문서에 넣고, 서비스가 장치 호스트가 된다. `Devices.FlexibleIov`에 `{EmulatorId, HostingModel: "External"}`을 두고, `HcsCreateComputeSystem` 뒤 `HcsStartComputeSystem` 앞에서 `HdvInitializeDeviceHost`와 `HdvCreateDeviceInstance`를 부른다. 장치를 실행 중에 더하는 것도 되지만(hyperv-virtiofs) DSA는 그럴 까닭이 없다. 장치 하나의 BAR 안에서 조각을 붙이고 떼면 되기 때문이다. 장치 제거(Remove)가 되지 않는 판이 있다는 제약도 이 방식에는 걸리지 않는다.
5. BAR의 크기는 장치가 `GetDetails`의 `ProbedBars`로 알리고, 게스트의 `pci-hyperv`가 VMBus의 높은 MMIO 창에서 그 크기에 맞춘 자리를 고른다. 그래서 VM 문서의 `HighMmioGapInMB`가 BAR를 담을 만큼 커야 한다. BAR는 주소 공간일 뿐이라 크게 잡아도 메모리를 쓰지 않는다. 다만 게스트 물리 주소 폭 안에 들어야 하므로 크기는 호스트의 물리 메모리를 올린 2의 거듭제곱으로 잡는다(39비트 주소 CPU에서도 64 GiB 호스트가 128 GiB 창과 MMIO 여유로 512 GiB 안에 든다).

### 결정과 구현

조각마다 섹션 하나를 만들고, HDV PCI 장치의 데이터 BAR에 실행 중에 붙였다 뗀다. 공유 메모리 영역(`Devices.SharedMemory`)은 그래픽 메모리에 더는 쓰지 않는다(동영상과 인쇄는 그대로다).

- 장치(`dsa/host/platform/windows/src/graphics_device.rs`). 서비스가 HDV로 PCI 장치 하나를 흉내 낸다(VID `0x1af4`, DID `0x10fd`, 서브시스템 `0x1af4:0x4447`, virtio의 어느 범위에도 들지 않는다). BAR 0은 허가 표(게스트 읽기 전용), BAR 2는 확인 칸, BAR 4는 데이터 창이다. 셋 다 64비트 BAR이고 창은 프리페치 가능이다. 표와 확인 칸의 BAR는 아래 단위가 가장 많이 늘었을 때를 담는 크기다(32 GiB 창이면 64 MiB와 8 MiB). 설정 공간 흉내(크기 알아내기, 주소 쓰기)는 플랫폼 중립이라 `dsa_host_core::graphics_memory::ConfigSpace`에 두었다. VM이 시작되면 표의 첫 단위 섹션을 BAR 0과 2의 앞에 붙인다. 그 전에 게스트가 닿으면 콜백이 서비스의 같은 섹션 뷰에서 읽고 쓴다.
- 장치가 거절될 때. 장치는 VM 문서에 있으므로 HCS가 VM을 만들 때, 서비스가 장치 호스트가 될 때(`HdvInitializeDeviceHost`, `HdvCreateDeviceInstance`), VM이 시작할 때 거절될 수 있다. 셋 다 호출의 결과로 알 수 있으므로, 같은 시작이 곧바로 장치만 빼고 다시 VM을 만든다(`StartAttempt::WithoutGraphicsDevice`). 인쇄 영역 같은 공유 메모리 영역은 그대로 둔다. 그 부팅의 호스트 가시 메모리는 복사 경로로 가고, 실패한 시작으로 기록되지 않는다. 까닭은 서비스 로그와 `ListGraphicsMemory`의 답(`GraphicsMemoryPieces.unavailable`), 창이 없어 거절된 `GrowGraphicsMemory`의 `detail`에 남는다. `vmdevicehost.dll`을 읽지 못하는 Windows에서는 문서에 장치를 처음부터 넣지 않는다.
- 창의 크기(`dsa_host_core::graphics_memory::data_window`). `graphics_shared_memory_mb`가 없으면 상한이 없고 창은 호스트 물리 메모리를 올린 2의 거듭제곱이다. 값이 있으면 그 값이 상한이고 창은 그 상한을 담는 2의 거듭제곱이다. 0이면 끈다. 창은 주소 공간이라 메모리를 쓰지 않는다. 그래서 호스트에 메모리가 있는 동안은 창이 차서 복사 경로로 가는 일이 없다. 창이 차는 것은 할당된 그래픽 메모리가 이미 호스트 물리 메모리만큼일 때뿐이다.
- 조각(`GraphicsPieces`, 로컬 API의 `GrowGraphicsMemory`, `ShrinkGraphicsMemory`, `ListGraphicsMemory`). 렌더러는 할당마다 창의 빈 범위와 허가 표의 빈 칸을 고르고 서비스에 그 범위를 청한다. 서비스는 `Global\DSA-GraphicsPiece-<SID>-<부팅 id>-<위치>` 섹션을 `SEC_COMMIT`으로 만들고(커밋 한도에 닿으면 실패하고, 그 할당은 복사 경로로 간다), 데이터 BAR의 그 위치에 붙인다. 렌더러는 같은 섹션을 이름으로 열어 창 예약(`VirtualAlloc2`의 자리 표시)의 같은 위치에 매핑하고(`MapViewOfFile3`, `MEM_REPLACE_PLACEHOLDER`), Vulkan으로 들인 뒤 허가 표에 열쇠를 마지막으로 쓴다. 게스트가 놓았다는 확인을 본 뒤 렌더러는 뷰를 풀고(`UnmapViewOfFile2`, 자리 표시는 남긴다) 서비스에 떼라고 한다. 서비스가 BAR에서 떼고 핸들을 닫으면 마지막 참조가 없어져 Windows가 그 섹션의 페이지와 커밋을 모두 돌려받는다. 새 할당은 늘 새 섹션을 받으므로 0으로 채우는 일(스크럽)도 없어졌다.
- 허가 표의 모양(`DSAGRNT3`). 창이 호스트 메모리만큼 크므로 64 KiB마다 칸을 미리 두면 표가 수십 MiB가 되고 그만큼 커밋을 늘 쥔다. 그래서 칸을 허가마다 두고, 표와 확인 칸을 조각처럼 쓰는 만큼 늘리고 줄인다. 칸마다 64바이트(열쇠, 창 안 위치, 길이, 순번, 주인)이고 확인 칸은 칸마다 8바이트다. 칸 n은 표의 (n + 1) × 64, 확인 칸은 (n + 1) × 8에 있어서(첫 자리는 머리와 쓰지 않는 확인 칸) 칸과 그 확인 칸이 늘 같은 단위에 든다. 단위는 8192칸이고 섹션 하나(표 부분 512 KiB, 확인 칸 부분 64 KiB)다. 첫 단위는 머리를 담고 부팅 내내 있다. 렌더러는 모든 칸이 쓰이고 있을 때 다음 단위를 서비스에 청하고(`GrowGraphicsTable`), 마지막 단위의 칸이 하나도 쓰이지 않으면 머리의 칸 수를 먼저 줄인 뒤 그 단위를 돌려준다(`ShrinkGraphicsTable`). 빈 칸은 가장 낮은 것부터 주므로 마지막 단위부터 빈다. 표가 가장 많이 늘 수 있는 단위 수는 창의 64 KiB마다 허가 하나를 담는 만큼이다(`table_units_max`: 창 ÷ 64 KiB ÷ 8192 + 1). 커널은 묶을 때 머리가 센 칸까지만 열쇠로 찾고 위치와 길이를 맞춰 본다.
- 커널(`dsa-shared-memory.patch`의 `dsa_graphics_memory.c`). 위 PCI 장치에 묶이는 드라이버를 더했다. 장치가 나타나는 것이 사건이고, init의 매개변수도 제어 채널의 알림도 기다리지 않는다. 창 전체를 `memremap`하지 않는다(호스트 메모리만큼 큰 창의 페이지 표가 수십 MiB가 된다). 묶은 허가의 범위만 묶여 있는 동안 write-back으로 매핑해 그 페이지의 메모리 형식을 정한다. 표도 통째로 매핑하지 않는다. 묶을 때 찾기가 닿은 단위만 매핑하고, 머리의 칸 수가 담지 않는 단위는 그때 푼다. 묶인 칸은 표만 한 비트맵 대신 xarray에 칸마다 둔다. 고정 영역을 매개변수로 알리는 길은 다른 호스트를 위해 남겼다(확인 칸은 그 영역의 앞 128 KiB, 두 단위). 두 아키텍처 모두 `android.config`에 `CONFIG_PCI_HYPERV=y`를 두었다.
- 사건. 늘리는 것은 할당이고, 줄이는 것은 게스트의 놓음(확인 칸과 #1220의 놓음 알림), 프로세스 끝, 렌더러 다시 시작이다. 렌더러가 다시 시작하면 서비스에 조각 목록을 묻고, 게스트가 쥐지 않은 조각과 어느 허가에도 속하지 않은 조각을 바로 돌려준다. 타이머, 주기적 확인, 고정 지연은 없다. Android가 Doze여도 아무것도 깨지 않는다.

### 기대(재지 않았다)와 확인하지 못한 것

| 기대 | 근거 |
|---|---|
| 앱을 닫은 뒤 렌더러의 커밋과 작업 집합, `vmmem`의 상주가 앱을 열기 전 수준으로 돌아온다 | 조각의 섹션이 닫히면 커밋과 페이지가 함께 돌아온다(위 1, 3) |
| 4090x2300 창의 3DMark Wild Life에서 "공유 메모리가 찼다"는 줄이 없다 | 창이 호스트 메모리만큼 크다 |
| 할당마다 서비스 왕복 하나가 더 든다(수백 마이크로초), 8192칸을 넘을 때마다 하나 더 | 앱의 호스트 가시 할당(`vkAllocateMemory`)과 준비 허가는 프레임마다가 아니다 |

- DSA의 VM(`LinuxKernelDirect`, 스키마 2.3)에서 `FlexibleIov` + `External` 장치와 `HdvInitializeDeviceHost`가 받아들여지는지: 공개된 성공은 bromure(Linux 게스트, HCS)와 WSL(`ExternalRestricted`)이다. 거절되면 같은 시작이 장치 없이 곧바로 이어지고 그 부팅은 복사 경로로 간다(위 "장치가 거절될 때"). 소유자 PC에서 확인해야 한다.
- 섹션으로 받친 BAR를 게스트가 write-back으로 매핑할 때 SLAT 매핑의 속도(복사 대역폭)와, `pci-hyperv`가 64비트 프리페치 BAR를 높은 MMIO 창에 놓는지. 실기에서 잰다.
- `HdvDestroySectionBackedMmioRange` 뒤 VM 작업자가 섹션의 참조를 바로 놓는지(놓지 않으면 커밋이 VM 정지까지 남는다). WSL의 DAX 창이 같은 호출로 창을 갈아 끼우므로 놓는다고 보지만 재지 않았다. 소유자 PC에서 앱을 닫기 전후의 시스템 커밋(`GetPerformanceInfo`)으로 확인한다.
- ARM64 Windows에서 HDV PCI 장치가 되는지는 알려진 것이 없다. 안 되면 같은 시작이 장치 없이 이어지고 그 부팅은 복사 경로로 간다.

### 허가 칸 수: 고정 16383칸에 닿을 수 있었는가

첫 구현은 칸을 16383개로 고정했다. 닿을 수 있는지 코드로 확인했다(2026-12-06).

- 허가 하나는 앱의 호스트 가시 `vkAllocateMemory` 하나다. 게스트 Mesa 패치(`guest/mesa/0015`)는 직접 매핑을 쓰지 않는 경로에서 할당마다 `mapSharedMemory`로 허가를 하나 받는다. 16 MiB 덩어리로 나눠 주는 것은 직접 매핑 경로(`CoherentMemory`)뿐이고, DSA는 그 경로를 쓰지 않는다. 가장 작은 허가는 64 KiB 한 알이다.
- 한 장치가 쥘 수 있는 할당 수는 `maxMemoryAllocationCount`이고, Vulkan 명세는 그 최솟값을 4096으로 정한다. 이 한도는 장치마다, 곧 게스트 프로세스마다 따로다. 최솟값만 주는 드라이버에서도 앱 넷이 작은 할당을 다 쓰면 16384개로 고정 칸을 넘는다. gralloc 준비 허가는 장치마다 하나씩 더해진다.
- 그래서 닿을 수 있다. 칸 수를 고정하지 않고 위의 단위로 늘리고 줄인다. 64 KiB 허가 16383개는 1 GiB여서, 고정 칸은 호스트에 메모리가 넉넉한데도 복사 경로로 보낼 수 있었다. 지금 표는 창이 담을 수 있는 가장 많은 허가(창 ÷ 64 KiB)까지 늘 수 있으므로 창보다 먼저 차지 않는다.

## R70. Firefox의 파이프라인이 `VK_ERROR_INITIALIZATION_FAILED`로 거절되어 창이 멈춘 까닭 (PR-3, NFR-5)

2026-12-06 소유자 PC(DSA 1.1.1-dev.76, Android 17 x86_64 이미지, Firefox 161.0.1, Samsung Galaxy Book, Intel Arc 내장 GPU, 32 GiB)에서 Firefox가 YouTube를 재생하는 동안 창에 글자만 보이고 영상 자리가 비었으며 페이지가 더 바뀌지 않았다. DSA 디코더 `c2.dsa.av1.decoder`는 초당 30장을 0장 버림으로 넘겼다. Gecko의 SurfaceView 레이어는 33번째 프레임에 머물렀다. 자료는 `.scratch/firefox-pipeline/`(Firefox GPU 프로세스 logcat, 게스트 그래픽 logcat, 창 관리자 로그의 렌더러 줄, SurfaceFlinger 덤프)이다.

### 본 것

- Firefox GPU 프로세스(pid 11610)의 WebRender Renderer 스레드(tid 11644)가 02:39:50부터 20초마다 한 번씩 ANGLE의 `vk_cache_utils.cpp` `createPipeline:8302`에서 `Internal Vulkan error (-3)`을 남겼다. 그 줄은 AOSP `external/angle` `android17-release`의 `GraphicsPipelineCache::createPipeline` 안 `ANGLE_VK_TRY(context, desc.initializePipeline(...))`이다(`android16-qpr2-release`에서는 8263행이라 Android 17 빌드와 맞는다).
- 실패마다 ANGLE이 메모리 표를 찍었다. 실패 사이에 그 프로세스의 할당은 계속 성공했다. 02:41:10에 `RenderBufferStorageImage` 4개가 02:41:30에 5개가 되었고, `TextureImage`는 70개와 67개 사이를 오갔다.
- 실패는 창을 바꾸자 Firefox를 다시 시작하지 않고 멈췄다. 마지막 실패는 02:59:32.945다. 소유자가 02:59:44에 창을 1949x1261에서 889x1261로 줄였고, 02:59:51에 보조 모니터(2560x1440, 120 dpi, 120 Hz)에서 주 모니터(2880x1800, 192 dpi, 60 Hz)로 옮겼다. 그 뒤 실패가 없었고 SurfaceView는 33번째에서 1151번째 프레임으로 갔다. 실패하는 동안 작업은 게스트 픽셀로 3085x2000이었고, SurfaceView의 버퍼는 3085x1939, 호스트의 창 텍스처는 3328x2048이었다.
- 같은 시간 게스트 디코더는 3840x2160 AV1을 디코딩했다(02:54 이후 로그). 창이 3085 픽셀 너비일 때 YouTube가 2160p를 골랐다.
- 렌더러 로그에는 실패의 줄이 없었다. 렌더러의 "GPU shared"는 02:14의 21.7 GB에서 02:55의 30.1 GB로 늘었다.

### 파이프라인의 입력 가운데 창 크기에 따르는 것 (소스를 읽은 것)

- ANGLE `android17-release`의 `GraphicsPipelineDesc::initializePipeline`(3467-3668행)이 채우는 `VkGraphicsPipelineCreateInfo`에는 창 크기가 들어가지 않는다. 뷰포트와 시저는 언제나 동적 상태다(4072-4079행). 특수화 상수는 `Dither` 하나뿐이고(`ShaderLang.h` 1013-1019행) 4444, 5551, 565 첨부에서만 0이 아니다. 화면 회전은 드라이버 유니폼으로 가고 파이프라인 키가 아니다. 렌더 패스(또는 동적 렌더링)는 형식과 샘플 수만 담는다.
- 창 표면의 크기가 바뀌면 `WindowSurfaceVk`는 `recreateSwapchain`(`SurfaceVk.cpp` 1613-1650행)으로 스왑체인 이미지와 깊이 및 MSAA 이미지만 다시 만든다. 파이프라인, 렌더 패스 캐시, 파이프라인 캐시는 그대로다.
- Firefox 161.0.1의 `RenderCompositorEGL::Resume`(195-255행)은 표면이 바뀌면 `EGLSurface`만 없애고 새로 만든다. GL 컨텍스트와 WebRender `Renderer`는 그대로다.
- 호스트에서 창의 표시 경로(창 텍스처, 모니터의 주사율)는 렌더러 자신의 장치에서 돈다. 게스트 장치의 `vkCreateGraphicsPipelines`와 함께 쓰는 것은 같은 프로세스의 드라이버뿐이다.
- 그래서 창의 크기와 모니터는 파이프라인의 입력을 바꾸지 않는다. 바꾸는 것은 앱이 그리는 내용(YouTube가 고르는 영상 해상도, 창 크기의 렌더 타깃)과, 이 프로세스가 드라이버에 쥐게 하는 GPU 메모리의 양이다.
- ANGLE은 거절된 파이프라인을 기억하지 않는다. 실패하면 `DIRTY_BIT_PIPELINE_DESC`가 남아 다음 그리기가 다시 만든다. 오류 줄은 거르지 않으므로 줄 하나가 `vkCreateGraphicsPipelines` 하나다. 그래서 20초에 한 줄은 그 그리기가 20초에 한 번만 있었다는 뜻이다. ANGLE, Android `libvulkan`, Firefox에서 20초 주기의 상수는 찾지 못했다(펜스 대기와 이미지 획득은 시간 제한 없음, 파이프라인 캐시 동기화는 60프레임마다, Firefox의 20초 상수는 GPU 프로세스를 끝내는 IPC 시간 제한뿐).

### 결과가 어디서 오는가

- gfxstream `d047a57228332d995d36600792fa9ccc26cf8ae6`의 `on_vkCreateGraphicsPipelines`(`VkDecoderGlobalState.cpp` 4222행)는 드라이버의 결과를 로그 없이 그대로 돌려준다. 게스트 Mesa(`224e91e39836d3ca31f80df2e0379e55c70574f8`)는 이 값을 만들지 않는다. 렌더러의 감싸개가 장치 항목이 없을 때 내던 같은 값은 표가 채워질 때마다 항목이 생기므로 타지 않는다. 그래서 결과는 호스트 드라이버의 것이다.
- 같은 장치의 메모리 할당이 실패 사이에 성공했으므로, 드라이버가 거절한 것은 일반 메모리가 아니라 새 파이프라인을 만드는 데 드는 그 장치나 그 프로세스의 드라이버 자원이다. 창을 줄이고 옮긴 뒤 실패가 멈춘 것은 두 가지로 설명된다. 하나는 그 자원이 드라이버가 이 프로세스에 세는 GPU 메모리에 묶여 있고, 큰 창의 버퍼와 4K 영상이 줄면서 자리가 난 것이다. 다른 하나는 거절된 파이프라인이 큰 창에서만 그리던 내용의 것이어서, 창이 바뀐 뒤 그 파이프라인을 청하지 않게 된 것이다. 코드와 이 로그로는 둘을 가르지 못한다. 드라이버는 거절의 까닭을 결과 값 밖에 알리지 않고, 이 로그에는 장치의 파이프라인 수도 드라이버의 메모리 예산도 없다.

### 렌더러의 "GPU shared"

- 이 값은 창 관리자가 PDH로 읽는 `\GPU Process Memory(*)\Shared Usage`를 프로세스의 모든 인스턴스(어댑터와 물리 GPU마다)에 걸쳐 더한 것이다(`compositor/gpu_counters.rs`). 비디오 메모리 관리자가 그 프로세스의 GPU 장치가 시스템 메모리 세그먼트에 둔 할당의 크기를 센다. 공유 텍스처와 가져온 메모리처럼 다른 곳에서 이미 커밋된 페이지도 그 할당의 크기로 센다.
- 커밋이 아니다. 30.1 GB는 드라이버가 알리는 힙(17.96 GiB)보다 크고, 이 PC의 메모리(32 GiB, 가용 2-3 GiB로 "short"가 잦음)로는 둘 수 없다. 같은 시각 렌더러의 비공개 커밋은 568에서 1366 MiB 사이를 오르내렸고 02:55에 921 MiB였다. 창 관리자의 비공개 커밋은 119에서 271 MiB였다. 렌더러가 스스로 센 할당(GPU 전용과 가져온 것)은 02:21의 2.6 GB가 가장 컸고 02:55에는 1.26 GB였다. "GPU shared"만 줄지 않고 늘었다.
- 렌더러의 코드에서 놓지 않고 쌓이는 것은 찾지 못했다. 창 텍스처는 새것이 오면 옛것의 Vulkan 객체와 NT 핸들을 닫는다(`dsa_gfx_display.cpp`의 `destroy_target`, `renderer/process.rs`의 `HeldTargets::keeping(1)`). 손님 장치의 할당은 감싸개가 세고, 장치가 없어지면 함께 지운다. 영상 디코더는 창 관리자 안에서 돈다. 렌더러가 세지 않는 것은 드라이버가 장치, 파이프라인, 셰이더 바이너리에 쓰는 메모리다. 드라이버 자신의 예산과 사용량(`VK_EXT_memory_budget`)이 그것을 보여 준다.

### 결정

- 거절된 파이프라인은 앱의 파이프라인 캐시가 있었을 때 캐시 없이 한 번 더 만든다. 만들어지면 그 캐시는 그 장치의 다음 파이프라인에서 빠진다.
- 장치 손실은 드라이버가 `VK_ERROR_DEVICE_LOST`를 줄 때만 앱에 간다. 잃은 장치는 큐와 펜스 호출에도 스스로 같은 값을 준다. 그 밖의 거절은 드라이버가 준 대로 앱에 간다. 앞 구현은 이 거절을 장치 손실로 바꿔 알렸고, 그러려고 손님 스레드가 읽는 디스패치 표의 함수 포인터를 실행 중에 고쳐 썼다(C++에서 정의되지 않은 동작). 그 길을 없앴다. 표는 gfxstream이 장치를 손님에게 넘기기 전 `wrap_device_table`에서만 쓴다.
- 거절은 손님 프로세스마다 한 줄로 렌더러 로그에 남는다. 호출, 프로세스, 드라이버의 결과, 렌더러가 한 일, 그 장치가 쥔 파이프라인 수, 드라이버가 이 프로세스에 세는 힙 사용량과 예산이 그 줄에 있다. 예산은 그 줄을 쓸 때만 묻는다.
- 규칙은 `dsa/graphics/include/dsa_pipeline_failure.h`에 있고, `dsa/graphics/tests/pipeline_failure_test.cpp`가 가짜 드라이버로 시험한다.

### 확인하지 못한 것

- 원인을 가르지 못했다(위). 다음에 같은 거절이 나오면 렌더러 로그의 한 줄에서 장치의 파이프라인 수와 드라이버의 사용량 대 예산을 본다. 사용량이 예산을 넘었으면 메모리 쪽이고, 넘지 않았는데 파이프라인이 수천이면 장치의 파이프라인 자원 쪽이다.
- 소유자 PC에서 고친 빌드로 같은 재생을 하지 않았다.
- 20초 주기의 원인을 코드에서 찾지 못했다.

## R71. 앱 방식 태스크의 밀도가 Chromium 웹 콘텐츠에 닿지 않는 까닭 (FR-4)

**질문.** 2026-12-06 소유자 PC(DSA 1.1.1-dev.76, Android 17 x86_64, Chrome 158.0.8127.107)에서 주 모니터는 200%(262 dpi), 보조 모니터는 125%(164 dpi)다. 보조 모니터의 Chrome 태스크 구성은 `164dpi`이고 툴바 아이콘도 164 dpi 크기였지만, 모바일 YouTube의 32 CSS px 칩이 52 px(1.625배), 20 CSS px 로고가 33 px(1.65배)로 262 dpi의 배율로 그려졌다. 앱 방식(FR-4)인 앱이 태스크 밀도를 웹 콘텐츠에서 읽지 못하는 까닭은 무엇이고, 어디를 고치면 되는가.

**기준.** 소스만 읽었다(2026-12-06). 이 PC에서 빌드하거나 실행하지 않았다. Chromium은 `refs/branch-heads/8127`(Chrome 158), AOSP `frameworks/base`는 `framework-lock.json`의 고정 리비전(Android 16 `45034f0`, Android 17 `94b4c16`)이다. 줄 번호는 Android 17이고, 괄호 안은 Android 16이다.

### 찾은 것

1. Chromium은 Android 12 이상에서 웹 콘텐츠 배율을 애플리케이션 컨텍스트로 만든 창 컨텍스트에서 읽는다. `ui/android/java/src/org/chromium/ui/display/PhysicalDisplayAndroid.java`의 `USE_CONFIGURATION`(50행, `SDK_INT >= S`)이 참이면 186행에서 `appContext.createWindowContext(display, TYPE_APPLICATION, null)`을 만들고, 196행의 `onConfigurationChanged`와 `DisplayAndroidManager.java` 83행의 `onDisplayChanged`(`updateDisplay`를 거쳐 `updateFromDisplay`, 다시 `updateFromConfiguration`)에서, 243행 `mWindowContext.getResources().getDisplayMetrics().density`를 읽어 308행 `updateCommon`으로 넘긴다. 이 값이 `ui/android/display_android_manager.cc` 142행 `set_device_scale_factor`가 되고, `WindowAndroid`의 디스플레이(`DisplayAndroid.getNonMultiDisplay`, `DisplayAndroid.java` 150행)를 거쳐 `RenderWidgetHostViewAndroid`의 `view_.GetDipScale()`로 렌더러에 간다. Android 12 전에는 `display.getRealMetrics`(339행)를 읽는다. 디스플레이 객체는 프로세스마다 디스플레이 id 하나에 하나다.
2. 창 관리자는 창 컨텍스트에 그것이 듣는 DisplayArea의 구성을 보낸다(`WindowContextListenerController.java` 379행(379행), `mContainer.getConfiguration()`). DisplayArea의 밀도는 모든 태스크가 함께 쓰는 디스플레이 0의 262 dpi이고, 태스크의 밀도(`WindowContainerTransaction.setDensityDpi`)는 거기 닿지 않는다. 그래서 Chrome의 뷰(액티비티 리소스, 164)와 웹 콘텐츠(창 컨텍스트, 262)가 갈렸다. 프로세스 구성은 마지막에 붙은 액티비티의 구성을 따르므로(`WindowProcessController.updateActivityConfigurationListener` 1835행(1694행)) 애플리케이션 리소스는 이미 164였다.
3. `Display.getMetrics`(2011행(1920행))와 `getRealMetrics`(2135행(2044행))는 컨텍스트 구성의 앱 경계와 최대 경계를 크기에 반영하지만, 밀도는 언제나 `DisplayInfo.getMetricsWithSize`(903행(909행))의 `logicalDensityDpi`다.
4. 구성 변경 뒤 앱 프로세스가 `onDisplayChanged`를 보내는 길은 이미 있다. `ClientTransactionListenerController.shouldReportDisplayChange`(229행(229행))가 참이면 `DisplayManagerGlobal.handleDisplayChangeFromWindowManager`(608행(518행))가 바뀐 것이 없어도 리스너를 부른다. 그런데 판단 기준 `WindowConfiguration.areConfigurationsEqualForDisplay`(885행(885행))는 최대 경계와 회전만 보고 밀도를 보지 않는다.
5. Android System WebView도 같은 `ui/android` 코드를 앱 프로세스 안에서 쓰므로, 앱 방식인 WebView 앱도 보조 모니터에서 같은 1.6배가 된다(코드로 본 것이고 PC에서 재지 않았다).

### 결정과 구현

프레임워크 패치 0021(Android 16, 17)로 앱이 밀도를 읽는 곳마다 태스크의 밀도를 준다. 정책(어느 태스크에 어떤 밀도를 주는가)은 그대로 호스트 코어에 있다. 시스템 방식 태스크는 밀도를 받지 않으므로 바뀌는 것이 없다.

- 창 관리자는 앱 창 종류(`FIRST_APPLICATION_WINDOW`에서 `LAST_APPLICATION_WINDOW`)의 창 컨텍스트에, 그 프로세스가 같은 디스플레이의 액티비티를 따르면 프로세스에 마지막으로 준 밀도와 그 밀도의 dp 크기를 준다. 프로세스에 다른 밀도를 줄 때(`setLastReportedConfiguration`) 그 창 컨텍스트들에 구성을 다시 보낸다.
- `Display.getMetrics`와 `getRealMetrics`는 디스플레이를 얻어 온 컨텍스트의 구성 밀도를 보고한다.
- 앱 프로세스는 컨텍스트 밀도의 변화도 디스플레이 변화로 알린다. 그래서 `DisplayManager` 리스너가 클라이언트 트랜잭션마다 한 번 `onDisplayChanged`를 듣는다.

남는 한계: 한 프로세스가 배율이 다른 두 모니터에 창을 띄우면 Chromium은 디스플레이 객체 하나만 가지므로, 웹 콘텐츠는 프로세스가 따르는 액티비티(마지막에 붙은 것)의 밀도를 따른다. 프로세스 구성과 애플리케이션 리소스도 이미 그렇다. 이것을 없애려면 Chromium을 고치거나 모니터마다 안드로이드 디스플레이를 따로 둬야 한다.

확인할 것: Framework build와 Test의 `framework.test.sh`, 그리고 설치한 빌드에서 보조 모니터의 Chrome과 WebView 앱으로 같은 칩(32 CSS px)이 약 33 px로 보이는지 잰다.

## R72. 업로드와 다시 읽기가 많은 GPU 계산이 원격 경로에서 잃는 시간: 코드로 따라간 비용 (PR-3, PR-7)

**질문.** 소유자 PC(Intel Core Ultra 7 155H, Arc, 1.1.1-dev.76, Android 17)의 긱벤치 7 GPU(Vulkan)에서 DSA는 Windows의 81%였다(R68). 그림을 올리고 결과를 다시 읽는 항목(Background Blur 73%, RAW 74%, Face Tracking 75%, Horizon Detection 76%)이 가장 많이 잃고, GPU 안에서 오래 계산하는 항목(Video Filter 95%, Path Tracer 88%)은 적게 잃는다. 그림 하나를 올리고, 디스패치하고, 결과를 다시 읽는 계산 앱의 한 바퀴가 앱에서 호스트 GPU까지 어디서 시간을 쓰는지 코드로 따라가고, 근거가 서는 비용을 없앤다.

**기준.** 소스만 읽었다. 이 PC에서 빌드하거나 실행하지 않았고, 설치된 DSA와 바탕 화면은 건드리지 않았다.

| 자료 | 판 |
|---|---|
| gfxstream 호스트 `host/vulkan/VkDecoder.cpp`, `VkDecoderGlobalState.cpp`, `VkDecoderInternalStructs.h` | `d047a572`에 `dsa/graphics/patches/0001`-`0052`(0002, 0003, 0008 제외)를 `git apply --recount`로 붙인 사본 |
| gfxstream 호스트 `host/ChannelStream.cpp`, `RenderChannelImpl.h/.cpp`, `RenderThread.cpp`(`main`의 앞부분), `renderControl_dec/renderControl_dec.cpp`, `renderControl_opcodes.h` | `d047a572`, android.googlesource.com에서 읽음(`ChannelStream.cpp`와 `RenderChannelImpl.h`는 `?format=TEXT`의 바이트 그대로) |
| mesa 게스트 `src/gfxstream/guest/vulkan_enc/ResourceTracker.cpp`, `VkEncoder.cpp` | `224e91e3`에 호스트 0002, 0003, 0008과 `patches/guest/mesa/0001`-`0019`를 붙인 사본 |
| 게스트 전송 `HvSocketStream`(patches/0001, guest/gfxstream 0002), 호스트 백엔드 `dsa/graphics/host/dsa_gfx_backend.cpp`, 전송 `dsa/protocol/transport/src/stream.rs`, Windows 콜백 `dsa/host/platform/windows/src/compositor/adapter.rs` | `origin/develop` `e6f6a9a0` |

줄 번호는 위 사본(패치를 붙인 뒤)의 것이다.

### 한 바퀴의 길

계산 앱의 한 바퀴는 이렇다: 매핑한 메모리에 입력을 쓰고(필요하면 `vkFlushMappedMemoryRanges`), 업로드, 디스패치, 다시 복사를 기록하고, 펜스를 걸어 제출하고, `vkWaitForFences`로 기다린 뒤, 출력을 무효화하고(`vkInvalidateMappedMemoryRanges`) 읽는다.

1. **메모리의 자리.** 호스트 가시 `vkAllocateMemory`는 게스트에서 `askSharedMemory`(장치마다 한 번의 왕복)와 호스트의 할당(동기 왕복), 그리고 허가를 묻는 `vkGetMemoryHostAddressInfoGOOGLE`(동기 왕복)를 거친다(`ResourceTracker.cpp` 3702-3870, 2005-2074). 호스트는 렌더러가 VM과 함께 쓰는 그래픽 메모리 창에서 떼어 `VK_EXT_external_memory_host`로 들인다(`VkDecoderGlobalState.cpp` 5900-5995). 이미지 전용 할당, 가져오기 이상을 바라는 할당, 드라이버가 형식을 받지 않는 경우만 복사 경로(게스트 사본)로 간다. 할당은 처음 한 번이고 바퀴마다 드는 비용이 아니다.
2. **업로드.** 공유 할당이면 앱이 쓴 바이트가 곧 호스트 GPU가 읽는 페이지다. 복사 경로면 제출 때 `flushShadowedMemory`(1669)가 커널이 본 쓰인 페이지만 비교해 `vkFlushMappedMemoryRanges`로 보낸다. 이 호출은 동기다(`VkEncoder.cpp` 2064-2161: 바이트를 실은 뒤 `VkResult`를 기다린다).
3. **제출.** `vkQueueSubmitAsyncGOOGLE`로 비동기다(6012-6030). 명령 버퍼 기록(`VulkanQueueSubmitWithCommands`)과 디스크립터 갱신(`VulkanBatchedDescriptorSetUpdate`)도 제출 때 몰아 간다(R21). 호스트는 디코딩 스레드에서 `vkQueueSubmit`을 부른다(`VkDecoderGlobalState.cpp` 6645-6812).
4. **기다림.** `vkWaitForFences`는 동기 왕복이다. 호스트는 디코딩 스레드에서 드라이버의 `vkWaitForFences`로 기다린다(8083-8152). 폴링은 없다. 게스트는 성공 뒤 복사 경로의 coherent 사본을 다시 읽는다(`ResourceTracker.cpp` 5775-5781, `invalidateShadowedMemory` 1756). 공유 할당만 있으면 다시 읽을 것이 없어 왕복도 없다. `vkGetFenceStatus`는 부를 때마다 동기 왕복이다(5693-5722). `vkQueueWaitIdle`과 `vkDeviceWaitIdle`도 동기 왕복이고, 호스트는 큐의 뮤텍스를 쥔 채 기다린다(6815-6834).
5. **다시 읽기.** 앱의 `vkInvalidateMappedMemoryRanges`는 동기 왕복이다(`VkEncoder.cpp` 2177-2260). 공유 할당이면 호스트는 크기 0을 답하고(`VkDecoder.cpp` 2070-2074) 드라이버의 `vkInvalidateMappedMemoryRanges`만 부른다.
6. **매핑.** `vkMapMemory`는 게스트 안에서 끝난다(왕복 없음).

### 이름 붙인 비용

**A. 게스트가 기다리는 호출마다 호스트 스레드 셋이 차례로 깬다.** 게스트 스트림은 호스트에서 `dsa_gfx_serve_stream`(`dsa_gfx_backend.cpp`, 바꾸기 전 619-704)을 거쳤다.
- 들어오는 길: 창 관리자 스레드가 소켓을 읽고(Windows `stream_read_trampoline`은 `RawStreamConnection::recv`를 부르는데, 이 함수는 읽을 때마다 `setsockopt`로 시간 제한을 다시 정하고 64 KiB를 0으로 채워 할당한다, `stream.rs` 262-292), 그것을 펌프의 64 KiB 버퍼로 복사하고, `RenderChannel::Buffer`로 한 번 더 복사해 채널 큐에 넣는다(`tryWrite`). 렌더 스레드가 깨어 큐에서 꺼내 자기 읽기 버퍼로 복사한다(`ChannelStream::readRaw`).
- 나가는 길: 렌더 스레드의 답은 `ChannelStream::commitBuffer`에서 쓰기 버퍼째 큐로 옮겨지고(다음 답은 새 버퍼를 할당한다), 두 번째 펌프 스레드(`dsa-gfx-reply`)가 깨어 꺼내 소켓에 쓴다.
- 그래서 동기 호출 하나에 호스트에서 깨는 스레드가 셋(읽기 펌프, 렌더 스레드, 답 펌프)이고, 들어오는 바이트는 호스트에서 네 번 복사된다(64 KiB `Vec`, 펌프 버퍼, 채널 버퍼, 렌더 스레드의 읽기 버퍼). 잠든 스레드를 깨우는 비용은 Windows에서 코어가 깨어 있으면 수 µs, 깊은 유휴 상태에서 깨면 수십 µs로 본다(추정이고 재지 않았다). 하이브리드 CPU(155H)에서는 깨는 스레드가 효율 코어로 갈 수도 있다.
- 비용의 크기(추정): 계산 앱의 한 바퀴에는 동기 왕복이 적어도 하나(펜스)이고, 비coherent 형식을 쓰면 플러시와 무효화로 둘이 더한다. 바퀴마다 호스트의 깨움이 3-9번에서 1-3번으로 준다. 복사 경로의 4 MiB 업로드는 호스트에서 4 MiB 복사 셋, 64 KiB 할당 64번, `setsockopt` 64번이 빠진다.

**B. 공유 할당의 플러시와 무효화가 아무 일도 하지 않는 왕복이다.** 호스트는 게스트에 보이는 모든 형식에서 `HOST_COHERENT`를 뗀다(R42, PR91410 보고 1.1). 그래서 Arc에서 게스트가 보는 형식은 `DL`, `DL|HV`, `DL|HV|cached`, 그리고 0012가 더한 `DL|HV|cached|coherent` 쌍둥이다. 쓰기를 위해 `HOST_COHERENT`를 요구하지 않는 앱은 1번을, 다시 읽기를 위해 `HOST_CACHED`를 고르는 앱은 2번을 받고, Vulkan이 요구하는 대로 쓴 뒤 플러시하고 읽기 전에 무효화한다. 공유 할당이면 호스트는 바이트를 옮기지 않고(`VkDecoder.cpp` 1953-1958, 2070-2074), 들인 호스트 형식이 `HOST_COHERENT`면(Arc, NVIDIA, Lavapipe의 호스트 가시 형식은 모두 그렇다, R42 2의 2) 드라이버의 두 호출도 아무 일을 하지 않는다. 그래도 게스트는 그때마다 답을 기다렸다. 바퀴마다 왕복이 1-2번이다.

**C. 복사 경로의 해시와 다시 읽기.** 공유 영역을 쓰지 못하는 할당(위 1)은 펜스마다 호스트가 매핑을 해시하고(`dsa_shadow_record.h`, R29), 게스트가 64 KiB 조각마다 묻는 다시 읽기 왕복이 한 번 더 든다. 공유 영역이 켜진 부팅의 일반 버퍼에는 해당하지 않는다. 이번 변경은 이 경로의 호스트 복사(A)만 줄이고 해시는 그대로 둔다.

**D. `vkGetFenceStatus` 폴링.** 부를 때마다 왕복이다. 펜스의 상태를 공유 메모리에서 읽게 하면 없앨 수 있지만, 그것은 PR-7에 새 대상을 더하는 일이고, 그 범위는 소유자의 합의가 필요한 `Draft`다. 긱벤치가 펜스를 폴링하는지도 알 수 없다(`vkWaitForFences`로 기다리면 해당하지 않는다).

**E. 그 밖에 본 것.** 제출 때의 `flushShadowedMemory`는 공유 할당만 있으면 잠금 하나와 할당 목록 한 바퀴뿐이다. `uploadForGpu`와 `readBackForCpu`는 gralloc 버퍼가 없으면 곧 돌아간다. 게스트 소켓(`HvSocketStream`)은 동기 호출마다 `send` 한 번과 `recv`로 기다린다. 이것은 바꿀 것이 없다.

### 고친 것

1. **렌더 스레드가 게스트 소켓을 스스로 읽고 답한다(A, 호스트 패치 0053, `dsa_direct_stream.h`).** `dsa_gfx_serve_stream`은 채널마다 직접 스트림(읽기와 쓰기 콜백)을 등록하고 빈 버퍼 하나로 렌더 스레드를 깨운다. `ChannelStream::readRaw`는 등록된 스트림이 있으면 소켓에서 렌더 스레드의 읽기 버퍼로 바로 읽고, `commitBuffer`는 쓰기 버퍼를 그대로 소켓에 쓴다. 펌프 스레드 둘(`dsa-gfx-reply`와 읽기 루프)이 없어지고, 부르는 스레드는 채널이 멈출 때까지 잠든다. 스트림이 끝나면(게스트가 닫음, 렌더러가 끝냄, 쓰기 실패) 렌더 스레드가 채널을 멈추고, 부르는 스레드가 스트림을 닫은 뒤 렌더 스레드가 끝나기를 기다려 콜백이 더 불리지 않게 한다. 직접 스트림이 없는 채널은 예전처럼 동작한다. Linux와 macOS 호스트의 읽기 콜백은 이미 렌더러의 버퍼로 바로 읽으므로 같은 이득을 그대로 받는다.
2. **원시 스트림을 부르는 쪽의 버퍼로 읽는다(A, `Connection::recv_into`).** Windows의 읽기 콜백은 `RawStreamConnection::recv_into`로 렌더 스레드의 버퍼에 바로 읽는다. 읽기 시간 제한은 바뀔 때만 정한다(읽기마다 `setsockopt`가 없다). 프레임을 쓰는 연결은 이 읽기가 없고 예전처럼 받는다.
3. **coherent 공유 할당의 플러시와 무효화는 보내지 않는다(B, 호스트 패치 0054, guest/mesa 0020, `dsa_shared_coherence.h`).** 게스트는 허가를 물을 때 오프셋 자리에 질문(`kGraphicsGrantAsksCoherence`)을 넣고, 렌더러는 들인 호스트 형식이 `HOST_COHERENT`면 오프셋의 0번 비트를 세워 답한다(허가는 64 KiB 경계에서 시작하므로 그 비트는 오프셋이 쓰지 않는다). 게스트 인코더는 앱의 플러시와 무효화에서 그런 할당의 범위를 빼고, 남는 범위가 없으면 아무것도 보내지 않는다. 다른 범위(복사 경로, 비coherent 호스트 형식)는 그대로 간다. 묻지 않는 게스트와 질문을 모르는 렌더러는 서로 오프셋만 주고받아 예전처럼 동작한다. 해제한 할당은 표에서 빠져, 같은 핸들 값이 다시 나와도 다른 메모리로 다룬다.

열쇠, 소유권, 놓음 확인, 커밋 뒤에 허가를 주는 순서, 복사 경로의 대체는 바꾸지 않았다. 타이머, 폴링, 고정 지연은 없다. 쉬는 동안 깨는 것도 없다: 부르는 스레드와 렌더 스레드 모두 소켓이나 채널의 사건에서만 깬다.

### 시험

- `tests/direct_stream_test.cpp`(`pr3_*`): 소켓이 잘라 받는 답을 모두 쓰기, 한 번의 읽기만 하고 더 기다리지 않기, 채널마다의 스트림 찾기와 찾은 뒤 더 묻지 않기.
- `test_direct_stream_patch.py`, `test_trim_wake_patch.py`: 0053이 채널 스트림만 바꾸고 지우는 줄이 없음, 펌프 스레드가 없음, 렌더 스레드를 깨우기 전에 등록함, 렌더 스레드가 끝난 뒤에만 등록을 지움.
- `host/test_host_renderer.py`의 `pr3_a_call_the_guest_waits_on_wakes_one_renderer_thread`: CI의 Vulkan 장치(Lavapipe, Windows는 같은 러너의 장치)에서 실제 렌더러에 소켓 쌍으로 게스트 스트림을 하나 열고, 렌더 컨트롤 호출 2000번(`rcGetRendererVersion`, 동기 왕복), 1024x1024 RGBA(4 MiB) 업로드(`rcUpdateColorBuffer`)와 다시 읽기(`rcReadColorBuffer`) 20번씩의 시간을 재어 찍는다. 다시 읽은 바이트가 올린 것과 같은지, 그리고 읽기와 답이 한 스레드(렌더 스레드)에서만 일어나고 그것이 스트림을 맡은 스레드가 아닌지 확인한다. 답이 다시 다른 스레드를 거치게 되면 실패한다. 시간에는 시험의 Python 콜백이 들어 있으므로 렌더러 몫의 상한이다.
- `tests/shared_coherence_test.cpp`(`pr7_*`, `pr3_*`): 묻는 게스트만 coherent 표시를 받음, 섞인 판은 오프셋만 주고받음, coherent 할당의 범위만 게스트에 남음, 해제한 할당은 잊음. 계산 앱 한 바퀴의 왕복 수 모형이 3에서 1(펜스)로 주는지 확인하고, 다시 셋이 되면 실패한다.
- `test_shared_coherence_patch.py`: 0054가 질문을 받은 게스트에만 표시를 주고, 0020이 매핑 전에 오프셋을 되돌리고, 두 호출 모두에서 잠금 전에 범위를 거르는지.
- `dsa/protocol/transport/tests/stream.rs`의 `pr3_a_raw_stream_reads_into_the_callers_buffer_with_one_call_a_read`, `pr3_a_framed_connection_has_no_raw_read`.

### 긱벤치 7 항목에 기대하는 것

- 변경 1과 2(호스트 깨움과 복사)는 동기 호출이 많은 항목을 움직인다. 그림을 올리고 결과를 다시 읽는 Background Blur, RAW, Face Tracking, Horizon Detection, 그리고 Super Resolution, Photo Filter, Particle Physics가 대상이다. 한 바퀴가 짧을수록(작은 그림, 많은 디스패치) 비중이 크다. GPU 안에서 오래 계산하는 Path Tracer, Fluid Simulation, Feature Matching, Video Filter는 거의 움직이지 않을 것으로 본다.
- 변경 3은 비coherent 형식(`HOST_CACHED`로 다시 읽기, `HOST_COHERENT`를 요구하지 않는 업로드)을 쓰는 항목에서만 움직인다. 긱벤치가 어떤 형식을 고르는지는 알 수 없다.
- 바퀴마다의 GPU 일과 펜스 기다림은 남는다. 손실 19% 가운데 얼마가 왕복인지는 재지 않았으므로, 이 변경 뒤의 점수로 판단한다.

### 확인하지 못한 것

- C++(헤더, 패치 0053과 0054, guest/mesa 0020, 백엔드)의 컴파일과 시험. 이 PC에는 수단이 없고 CI가 처음 돌린다. 0053과 0054, 0020은 위 사본에 적용되는 것까지 확인했다. `RenderThread::waitForFinished`가 공개 멤버인지는 `RenderChannelImpl`의 소멸자가 그것을 부르는 것에서 끌어낸 것이다.
- 측정값. 위 Lavapipe 시험이 찍는 왕복과 처리량은 CI의 Graphics test에서 처음 나온다.
- 소유자 PC의 1.1.1-dev.76 부팅에서 긱벤치의 호스트 가시 메모리가 공유 영역에 있었는지. logcat의 `host-visible memory is mapped from`(공유) 또는 `host-visible memory is copied through the stream`(복사) 줄과 렌더러 로그의 `graphics memory:` 줄로 확인한다. 복사였다면 C의 해시가 손실의 큰 몫일 수 있다.
- 긱벤치가 펜스를 폴링하는지, 어떤 메모리 형식을 고르는지.

### 결정

SPEC과 INTENT는 바꾸지 않았다. D(펜스 상태를 공유 메모리로 읽기)는 PR-7의 다음 대상으로 소유자에게 묻는다.

## R74. winget, Microsoft Store, 무료 코드 서명 (FR-1, FR-15, FR-37)

2026-12-06에 소유자가 winget과 Microsoft Store 배포를 물었고, 모든 Windows 릴리스를 서명한 뒤 내기로 했다. 그 뒤 배포 채널과 서명은 나중으로 미뤘다. 이 절은 그때 읽은 것을 남긴다. 웹 문서는 모두 2026-12-06에 읽었다.

### winget

- 매니페스트는 설치 파일 URL, `InstallerSha256`, 설치 형식, 조용한 설치 스위치, 아키텍처를 적는다. 서명 규칙은 MSIX에만 있고 EXE와 MSI는 서명 없이도 검증을 지난다. (https://learn.microsoft.com/en-us/windows/package-manager/package/manifest, https://github.com/microsoft/winget-pkgs)
- 제출은 `microsoft/winget-pkgs`에 내는 공개 PR이고 winget 팀이 병합한다. CI에서는 Komac이나 wingetcreate가 포크와 PAT로 새 버전 PR을 낸다. 첫 버전은 손으로 낸다. (https://github.com/russellbanks/Komac, https://github.com/microsoft/winget-create)

### Microsoft Store

- Store가 다시 서명하는 것은 MSIX뿐이다. DSA는 MSIX에 담을 수 없다. LocalSystem 서비스(`localSystemServices`)는 Store 앱에 대부분 승인되지 않고, hvsocket 서비스의 HKLM 등록, 가상 머신 플랫폼 켜기, 앱별 AppUserModelID를 가진 창 프로그램을 MSIX가 할 수 없다. INTENT D20과 같은 결론이다. (https://learn.microsoft.com/en-us/windows/uwp/packaging/app-capability-declarations, https://learn.microsoft.com/en-us/windows/msix/desktop/desktop-to-uwp-prepare)
- EXE와 MSI로 내면 Store는 우리 HTTPS URL의 파일을 그대로 쓰고 다시 서명하지 않는다. 설치 파일과 그 안의 모든 PE 파일이 Microsoft Trusted Root Program의 CA로 서명되어야 한다. (https://learn.microsoft.com/en-us/windows/apps/publish/store-policies 10.2.9, https://learn.microsoft.com/en-us/windows/apps/publish/publish-your-app/msi/app-package-requirements)
- Partner Center 개인과 회사 계정의 등록비는 이제 없다. 계정은 서명을 대신하지 않는다. NT 서비스 의존(정책 10.2.4)은 인증 메모에 밝혀야 하고, 개인정보 처리방침이 필요하다(정책 10.5.1).

### 무료이거나 거의 무료인 서명

| 방법 | 비용 | 게시자 이름 | Store에 맞는가 |
|---|---|---|---|
| SignPath Foundation | 무료 | SignPath Foundation | 프로젝트 자신의 소스로 빌드한 것만 서명하므로 `gfxstream_backend.dll`(업스트림 소스와 우리 패치)과 제3자 DLL을 서명하지 못할 것으로 본다(추정). 평판 심사와 릴리스마다 손 승인이 있다. (https://signpath.org/terms) |
| Certum Open Source Code Signing | 클라우드 연 49유로 | Open Source Developer <개인 실명> | 우리가 배포하는 PE를 모두 서명할 수 있고 루트가 Microsoft 목록에 있다. 공식 CI 연동은 없다. 한국 거주자 발급 여부는 문서에 없다. (https://shop.certum.eu) |
| Azure Artifact Signing | 월 9.99달러부터 | 확인된 법적 이름 | 개인은 미국과 캐나다만 받는다. Microsoft 표가 Store 자격을 No로 적는다. (https://learn.microsoft.com/en-us/azure/artifact-signing/quickstart) |

.NET Foundation, OSSign 등 재단 프로그램은 소속 프로젝트만 받거나 지금 신청을 받지 않는다.

### SignPath Foundation의 조건 (2026-12-16에 다시 읽음)

https://signpath.org 와 https://signpath.org/terms 를 읽었다. 신청하지는 않았다.

- 무료다. 게시자는 SignPath Foundation이고, 프로젝트 이름은 파일의 제품 이름에 적는다.
- 우리 소스로 빌드한 파일은 서명한다. 고치지 않은 남의 오픈 소스 파일은 서명하지 않지만, 서명한 설치 파일 안에 서명 없이 담을 수 있다.
- 업스트림을 고쳐 빌드한 파일은 업스트림이 서명된 빌드를 내고 우리가 공개된 포크에서 그 브랜치를 따라갈 때만 된다. 지금 이 규칙에 걸리는 Windows 파일은 없다.
  - gfxstream: `gfxstream_backend.dll`을 싣지 않고 `dsa-gfx.exe`에 정적으로 링크한다(`dsa/third-party.toml`). 서명할 것은 우리 프로그램인 `dsa-gfx.exe` 하나다.
  - 커널: 소스의 관리자는 우리가 아니지만, 진짜 커널은 Windows 실행 파일이 아니라 ELF 파일(`vmlinux`)이고 우리 Rust 프로그램이 읽어 올린다(`dsx/kernel/image.rs`). 서명할 것은 그 프로그램이다. ELF 파일에는 Authenticode 서명을 붙일 수 없으므로, 올리기 전에 우리 프로그램이 파일을 확인해야 한다(INTENT의 "로드하는 코드는 서명을 확인한다").
  - 두 판단은 조건의 글을 읽고 한 것이고, SignPath의 확인을 받은 것은 아니다.
- 모든 구성 요소가 OSI가 인정한 라이선스여야 하고 비공개 코드를 담을 수 없다. 이미 그 모양으로 낸 릴리스와 어느 정도의 평판이 있어야 하며, 평판의 숫자 기준은 적혀 있지 않다.
- 팀원 모두 다단계 인증을 쓰고, 릴리스마다 사람이 서명을 승인하며, 홈페이지와 내려받기 페이지에 코드 서명 정책을 적는다.
- 보안을 우회하는 기능이 있는 프로그램은 받지 않는다. 드라이버 서명은 적혀 있지 않다. WinFsp의 드라이버는 이미 서명되어 있어 우리가 서명할 드라이버는 없다.

### 창 프로그램의 서명

`app_exe.rs`는 `dsa-app-window.exe`를 복사한 뒤 `UpdateResourceW`로 버전 정보, 아이콘, RCDATA를 다시 쓴다. Authenticode 해시는 `.rsrc`를 덮으므로 원본을 서명해도 복사본의 서명은 깨진다. 서명을 지키려면 원본을 바이트 그대로 복사하고 아이콘을 옆 파일과 바로 가기에서 주어야 한다. 작업 관리자의 "프로세스" 탭이 앱마다 무엇을 보이는지는 PC에서 확인해야 한다.

### 결정

소유자가 2026-12-06에 winget, Store, 코드 서명을 나중으로 미뤘다. SPEC과 INTENT는 바꾸지 않았다. 다시 시작할 때 서명 공급자(FR-37, PROJECT Q7)부터 정한다.

2026-12-16에 소유자가 서명 공급자를 SignPath Foundation으로 정했다. winget과 Store는 그대로 미뤄 둔다.

## R75. 호환 레이어와 VM 사이: 커널 인터페이스만 다시 만드는 런타임 (Twoyi, silike) (INTENT_legacy D1, D2)

2026-12-07에 소유자가 Twoyi와 silike를 써 보고 물었다. 둘 다 기존 호환 레이어보다 훨씬 자연스럽고, Twoyi는 WebAssembly 위에서도 자연스럽다. 이 절은 그 원리를 정리한다. 두 제품 모두 지금 소스를 공개하지 않으므로, 사이트에 적힌 것과 추론을 나눠 적는다. 웹 문서는 모두 2026-12-07에 읽었다.

### 읽은 것

- https://twoyi.app, https://twoyi.app/changelog: 현재 Twoyi. 만든 사람은 weishu(KernelSU, VirtualXposed의 저자)다.
- https://github.com/twoyi/twoyi: 예전 오픈소스판(MPL-2.0). 2023-04에 "lack of any revenue"를 이유로 중단했다. 안의 ROM(rootfs)은 공개한 적이 없다.
- https://silike.app: 같은 만든 이("From the makers of Twoyi")의 iOS 앱 실행기.

### Twoyi: 사이트가 말하는 것

- "A runtime, not an emulator". 리눅스 커널을 부팅하지 않고, 안드로이드가 필요로 하는 리눅스 커널 인터페이스(시스템 콜)를 Twoyi가 사용자 공간에서 스스로 제공한다. 하드웨어도 흉내 내지 않는다. ART, system_server, 시스템 앱 등 나머지 안드로이드는 그대로다.
- 변경 기록의 "more Linux system calls"(1.2.6), "Android now runs with SELinux"(1.5.0)는 커널 인터페이스를 직접 넓혀 가는 방식이라는 뜻이다.
- Android 호스트: 안드로이드 프로세스가 휴대폰 CPU에서 기계 에뮬레이션 없이 돈다. root와 ADB가 필요 없다.
- iOS 호스트: JIT을 쓸 수 없으므로 시스템 코드를 빌드 때 ARM64 네이티브 코드로 미리 번역하고, 나머지는 인터프리터가 돌린다.
- 웹: "the same runtime, compiled to WebAssembly". 미리보기이고 네트워크가 없으며 새로고침하면 데이터가 없어진다.
- 부팅: Android에서 약 1초(첫 준비 약 1분은 별도), iPad mini(A17 Pro)에서 1.68~1.74초(n=6).
- 32비트 앱은 지원하지 않는다.

사이트는 binder, ashmem과 memfd, 그래픽 경로(gralloc, HWC, GLES와 Vulkan을 무엇에 잇는지), iOS에서 fork와 mmap과 시그널을 어떻게 하는지, 웹판의 스레드와 프로세스를 설명하지 않는다.

### silike: 사이트가 말하는 것

- "rebuilds the system that iOS apps expect, much as Wine does". iOS 프레임워크를 처음부터 다시 구현한 것이고, 애플 코드는 사용자가 가져온 IPA뿐이다.
- Android(ARM64)에서는 앱 코드가 CPU에서 그대로 돌고, 브라우저에서는 같은 시스템이 웹 페이지로 돈다. 사이트는 WebAssembly라고 적지 않지만 첫 실행에 약 57 MB를 받는다.
- 즉 silike는 Twoyi와 원리가 다르다. 커널 경계가 아니라 위쪽 API 층을 다시 만든다. iOS의 진짜 시스템은 가져다 쓸 수 없으므로 이 길밖에 없다.

### 세 가지 자리

Android를 다른 OS 위에서 돌리는 방법은 무엇을 다시 만드느냐로 나뉜다.

| 방식 | 다시 만드는 것 | 그대로 쓰는 것 | 예 | 자연스러움 | 시작 비용 |
|---|---|---|---|---|---|
| API 호환 레이어 | 프레임워크 API(위쪽 층) | 앱 코드 | Wine, mac.apk 류, silike | API의 미묘한 동작마다 어긋남이 드러난다 | 작다 |
| 커널 인터페이스 런타임 | 시스템 콜, binder 등 커널 경계 | 커널 위의 안드로이드 전체 | Twoyi, WSL1(리눅스에 대해) | 앱이 보는 것은 진짜 프레임워크라 VM에 가깝다 | 커널 부팅과 장치 탐색이 없어 1초 안팎 |
| VM | 하드웨어(가상 장치) | 커널을 포함한 전부 | DSA, WSA, WSL2, 에뮬레이터 | 가장 높다 | 커널 부팅이 있다(DSA는 이 PC에서 16.7~18.8초, 2026-12-07 dev.79) |

가운데 자리가 자연스러운 까닭(추론): 앱이 닿는 면은 프레임워크 API로, 크고 계속 바뀐다. 커널 경계는 그보다 훨씬 좁고 안정적이다(시스템 콜 수백 개, binder ioctl, 몇몇 장치 파일). 좁은 면을 정확히 맞추면 넓은 면은 진짜가 맡는다. 어려운 곳은 binder, memfd, futex, mmap, 시그널, SELinux, cgroup을 안드로이드가 믿을 만큼 정확히 흉내 내는 일이다. 커널 쪽을 오래 다룬 저자라는 점이 이 방식을 가능하게 한 것으로 보인다. 커널에서 따로 숨은 기법을 찾았다는 근거는 사이트에 없다.

### WebAssembly에서 빠른 까닭 (추론)

사이트는 웹판의 성능 수치도 구조도 적지 않는다. 가장 그럴듯한 설명은 iOS판의 미리 번역을 웹에도 쓰는 것이다.

- ARM64로 된 시스템 코드(ART가 미리 컴파일한 코드 포함)를 빌드 때 WebAssembly로 번역해 두면, 브라우저 엔진이 그것을 다시 네이티브로 컴파일한다. 실행 중에 게스트 명령을 하나씩 해석하는 비용이 없다.
- 시스템 콜이 VM 경계를 넘지 않는다. 같은 모듈 안의 함수 호출이다.
- 하드웨어 에뮬레이션과 커널 부팅이 없다.

확인하려면 run.twoyi.app이 받는 모듈의 크기와 구성, 번역되지 않은 코드(앱이 설치 뒤 만드는 코드)의 속도를 재야 한다. 이번에는 재지 않았다.

### DSA에 대해

- DSA는 VM 자리를 골랐다(INTENT_legacy D1 전용 VM, D2 커널 동봉). 호환성은 가장 높지만 부팅이 있다. DSA는 Doze를 쉬는 상태로 두어(INTENT_legacy D7) 앱이 부팅을 기다리지 않게 하므로, 부팅 시간은 첫 시작과 업데이트 뒤에만 보인다.
- Windows 호스트에서 가운데 자리를 쓰려면 리눅스 시스템 콜을 NT 위에 구현해야 한다. WSL1이 그 일을 했고, Microsoft는 mmap과 파일 시스템 의미 같은 호환성 문제로 WSL2(VM)로 옮겼다. Twoyi가 Android 호스트에서 특히 쉬운 것은 호스트가 원래 리눅스라 대부분의 시스템 콜을 그대로 넘길 수 있기 때문으로 보인다(추론). macOS와 Linux 호스트에서는 사정이 다르다. Linux 호스트는 Twoyi의 Android 호스트와 같은 조건이다.
- 이 절은 결정을 바꾸지 않는다. 가운데 자리가 있다는 것, 그리고 그것이 "커널 경계만 정확히 맞추면 위는 진짜가 맡는다"는 원리라는 것을 기록해 둔다. 부팅 시간이나 호스트별 백엔드를 다시 따질 때 비교할 자리다.

### 결정

없다. 소유자가 2026-12-07에 이 중간 자리를 알고 있는 것이 중요하다며 정리를 요청했다. INTENT와 SPEC은 바꾸지 않았다.

## R76. 모바일과 웹 호스트: Android, iOS와 iPadOS, 브라우저의 WebAssembly (INTENT_legacy D1, D2, D4, D5, D6, D9, D26, D33)

**기준.** 2026-12-07. 소유자가 같은 날 세 호스트를 더하는 길을 물었다(PROJECT "호스트 확장"). 기기에서 실행해 보지 않았고 코드도 쓰지 않았다. 항목마다 근거의 종류를 R21처럼 표시한다: **[소스]**(코드나 정책 파일), **[문서]**(공식 문서와 스펙), **[보도]**(언론, 커뮤니티, 저장소 README와 이슈), **[R21]**(R21이 이미 소스로 확인한 것), **[추론]**(읽은 것에서 이끌어 낸 것).

**읽는 방법의 한계.** 이번 세션에는 웹 페이지 전체를 여는 도구가 없었다. 웹 자료는 모두 2026-12-07에 검색 엔진이 보여 준 페이지 발췌로 읽었다. 그래서 발췌끼리 어긋나는 곳(아래에 적는다)은 판정하지 않고 둘 다 적는다. AOSP 소스의 사실은 R21이 2026-11-08에 직접 읽은 것을 다시 쓴다. 파일을 내려받지 않았다.

### 질문

INTENT_legacy D33은 VM 경계를 지킬 것(하이퍼바이저 격리, 진짜 리눅스 커널, 키와 신원)과 허물 것(메모리, 전원과 시간, 장치, 네트워크, 파일, 보이는 모습)으로 나눈다. 세 호스트마다 묻는다.

1. 그 플랫폼이 지킬 경계를 어디까지 허락하는가.
2. 허락하지 않는 경계는 무엇으로 대신하는가.
3. 사용자는 무엇을 얻는가. C2(태스크마다 진짜 호스트 창)를 지키는가, 아니면 그 플랫폼에서 가장 가까운 것은 무엇인가.
4. DSA의 지금 코드에서 무엇을 다시 쓰고, 무엇을 새로 만들고, 위험은 무엇이며, 첫 실험은 무엇인가.

### 읽은 것

버전과 날짜가 발췌에 있는 것만 적는다. 읽은 날은 모두 2026-12-07이다.

- Android 호스트
  - R21의 AOSP 소스: `packages/modules/Virtualization` `android17-release`(22f1c9e), `system/sepolicy` `android17-release`(e066568), `frameworks/base` `android16-release`(99b01a6).
  - AVF 문서: https://source.android.com/docs/core/virtualization/usecases , `custom_vm.md`(https://android.googlesource.com/platform/packages/modules/Virtualization/+/f0271f36388ec9630d89ff8b3ee4cb22e2ca3eaf/docs/custom_vm.md), Android Developers 블로그 "Virtual machines as a core Android primitive"(2023-12).
  - AVF 디스플레이 백엔드: https://android.googlesource.com/platform/packages/modules/Virtualization/+/HEAD/libs/android_display_backend/crosvm_android_display_client.cpp , GrapheneOS 미러의 해설 https://deepwiki.com/GrapheneOS/platform_packages_modules_Virtualization/9.1-device-assignment-and-display , LPC 2025 발표 "A Linux VM on Android via AVF".
  - Terminal의 그래픽: Android Authority(Pixel 10 gfxstream, https://androidauthority.com/pixel-10-linux-apps-gpu-acceleration-3608754/ ; 그래픽 앱, https://www.androidauthority.com/linux-terminal-graphical-apps-3580905/), Gadget Hacks(Canary 2603).
  - 데스크톱 창: https://source.android.com/docs/core/display/desktop-windowing , Android Developers 블로그(2025-06, 연결된 디스플레이), 최근 화면 문서 https://developer.android.com/guide/components/recents .
  - Waydroid: Arch 위키 https://wiki.archlinux.org/title/Waydroid , https://docs.waydro.id . 옛 Twoyi: https://github.com/twoyi/twoyi .
- iOS와 iPadOS 호스트
  - 하이퍼바이저: ztcl 이슈 #544(https://github.com/beetlebugorg/ztcl/issues/544 , Xcode 27.0 SDK를 확인한 기록), UTM 문서 https://github.com/utmapp/UTM/blob/main/Documentation/Architecture.md , https://docs.getutm.app/installation/ios/ , `utmapp/Hypervisor`의 `ios_hv.entitlements`, Husk 이슈 #146, https://worthdoingbadly.com/hv/ , https://github.com/cloverfield11/ios26-hypervisor-research .
  - App Review: https://developer.apple.com/app-store/review/guidelines/ (발췌만), 2024-08 4.7 개정 보도(MacRumors, AppleInsider), UTM SE 승인과 EU 대체 마켓 거절 보도(The Verge 요약, OMG! Ubuntu, Tom's Hardware), Apple 개발자 포럼 스레드 823129.
  - JIT: StikDebug(https://github.com/StikDebug/StikDebug), PiunikaWeb(2026-03-26, iOS 26.4), libretro 포럼, juejin의 iOS 26 JIT 글, TCI와 JIT 비교 gist(https://gist.github.com/samhenrigold/e958109a1774c8a466c0ae33e1fb6816).
  - EU 대체 브라우저 엔진: https://developer.apple.com/support/alternative-browser-engines , BrowserEngineKit 문서.
  - TrollStore: https://github.com/opa334/TrollStore README.
  - 창: https://developer.apple.com/documentation/uikit/supporting-multiple-windows-on-ipad , TN3187, Apple 개발자 포럼의 iPadOS 26 창 스레드(819375, 806403, 826572).
  - Twoyi: https://twoyi.app , weishu의 X 글(https://x.com/weishu1024/status/2127235958743703555), R75.
- WebAssembly 호스트
  - unkernel: https://github.com/pithings/unkernel README, https://docs.unkernel.dev , npm `unkernel` 0.3.0, heise(https://www.heise.de/en/news/unkernel-Linux-kernel-boots-in-browser-as-WebAssembly-in-under-a-second-11548889.html), 제3자 해설 두 편(dev.to jamilxt, tobias-weiss.org), 미러 vincentjanv/unkernel.
  - linux-wasm: LKML "Port of Linux to WebAssembly"(Joel Severin, 2025-11-01, https://lkml.iu.edu/2511.0/00248.html), LWN https://lwn.net/Articles/1044787/ , Phoronix 보도.
  - BrowserLinux 이슈 #6 "Android guest support (AOSP / Cuttlefish-based image)"(https://github.com/aravind-manoj/BrowserLinux/issues/6).
  - Twoyi Web: https://run.twoyi.app .
  - v86: https://github.com/copy/v86 .
  - 브라우저 기능: JSPI(web-features 탐색기, Mozilla 출시 의향 스레드 2026-06-10), Memory64(SpiderMonkey 블로그 2025-01-15, caniuse, WebKit 버그 300538), WebGPU(https://web.dev/blog/webgpu-supported-major-browsers , gpuweb 위키 Implementation Status 2026-05-28 편집), OPFS(MDN, web.dev, WebKit 블로그), Direct Sockets(https://developer.chrome.com/docs/iwa/direct-sockets , WICG explainer).

### 1. Android 호스트 (폰, 태블릿, Android 데스크톱 모드)

INTENT_legacy D26은 폰을 PC의 VM 백엔드로 쓴다. 이 절은 폰이나 태블릿 자신이 호스트가 되어 그 화면에 창을 띄우는 경우다. 게스트와 VM 쪽은 INTENT_legacy D26과 거의 같고, 바뀌는 것은 창과 렌더러가 폰 안에 있다는 점이다.

#### 1.1 VM을 만들 수 있는 기기와 권한

- **비보호 VM이 되는 칩.** [R21] Pixel 7 이후(Pixel 6, 6 Pro는 부트로더 잠금 해제와 `fastboot oem pkvm enable`), Exynos 2500, 2600, 1580(Galaxy Z Flip7, S26, S26+, A56), Dimensity 9400+ 이후(Galaxy Tab S11, Xiaomi 15T Pro). Snapdragon은 Gunyah가 보호 VM만 허락하므로 대상이 아니다. 지원 여부는 `ro.boot.hypervisor.vm.supported`로 안다. [문서] AVF 블로그는 앱이 VM 관리자의 기능을 물어 비보호 VM 지원을 보호 VM과 따로 확인한다고 적는다. 2026년의 기기 목록을 공식 문서에서 찾지 못했다. 찾은 곳: source.android.com의 AVF 문서, `custom_vm.md`, 검색 결과의 Android Authority 기사.
- **권한.** [R21] `MANAGE_VIRTUAL_MACHINE`은 `signature|preinstalled|development`, `USE_CUSTOM_VIRTUAL_MACHINE`은 `signature|development`다. DSA 이미지 같은 raw 설정은 "custom"이라 둘 다 필요하다. [문서] `custom_vm.md`는 VM 실행 앱에 `pm grant`로 `USE_CUSTOM_VIRTUAL_MACHINE`을 준다. [문서] AVF 블로그는 AVF를 "privileged applications와 platform developers"를 위한 것으로 적는다.
- **세 가지 길.** [추론]
  1. Play로 받은 일반 앱: 스스로 두 권한을 얻을 수 없다. 사용자가 한 번 USB 디버깅이나 무선 디버깅으로 `pm grant`를 해야 한다(`development` 보호 수준이라 허용된다, [R21]). Java API는 `@SystemApi`이고 사용자 이미지 설정은 숨은 API라, 숨은 API 제한을 넘거나 `virtmgr`를 직접 실행해 안정되지 않은 AIDL을 말해야 한다([R21]). APEX 갱신마다 깨질 수 있다.
  2. OEM이 미리 싣는 privileged 앱: `preinstalled`로 `MANAGE_VIRTUAL_MACHINE`을 받지만 `USE_CUSTOM_VIRTUAL_MACHINE`은 `signature`(플랫폼 서명)나 `development`라 OEM의 협조 없이는 안 된다. Linux Terminal(`com.android.virtualization.terminal`)이 이 자리다([R21]).
  3. 사용자 정의 ROM(LineageOS 등)에 DSA를 플랫폼 서명으로 넣기: 권한은 모두 되지만 사용자 범위가 아주 좁다.

#### 1.2 게스트, 메모리, CPU

- **게스트 이미지.** [R21] INTENT_legacy D26과 같은 변형이 필요하다: crosvm arm64용 커널 구성(장치 트리, virtio-pci, virtio-blk, virtio-vsock, 페이지 보고 balloon, 8250 콘솔), virtio-blk와 파티션 GUID로 찾는 fstab. binder 내장, memfd, cgroup 패치는 그대로다.
- **vsock 방향.** [R21] 앱 쪽은 vsock을 `listen`할 수 없고 `IVirtualMachine.connectVsock(port)`로 게스트에 걸기만 한다. DSA 게스트의 모든 연결은 게스트가 `VMADDR_CID_HOST`로 거는 방향이라, D26의 "게스트 쪽 연결 중개"가 여기서도 필요하다. 같은 부품이다.
- **메모리 반환.** [R21] 빈 페이지 보고는 설정에 `balloon`을 요청하고 기기가 `hypervisor.memory_reclaim.supported`를 참으로 둘 때만 켜진다. 기기마다 다르다. [추론] VM 메모리는 crosvm 프로세스의 익명 메모리라 폰 커널이 zram으로 내보낼 수 있다. 게스트 zram과 폰 zram의 이중 압축은 INTENT_legacy D33의 "이중 압축"과 같은 문제다.
- **살아 있게 두기.** [R21] 화면이 꺼져 기기가 잠들면 vCPU가 멈춘다. Terminal은 사용자가 고른 시간 동안 `PARTIAL_WAKE_LOCK`을 잡는다. 앱 UID의 부분 웨이크 락은 Doze가 끄지만, 포그라운드 서비스 상태에서는 끄지 않는다. [추론] 포그라운드 서비스가 늘 VM을 붙잡으면 폰은 깊은 절전에 못 들어가 배터리가 빨리 준다. INTENT_legacy D33의 "전원과 시간" 경계를 폰에서 허무는 방법은 게스트의 `RTC_WAKEUP` 알람과 푸시 대기를 호스트 안드로이드의 `AlarmManager`와 네트워크 깨움에 맡기고, 그 사이 VM은 crosvm `suspend`로 멈추는 것이다. 이것은 설계 제안이고 확인한 것이 아니다.

#### 1.3 그래픽

- [보도] Pixel 10은 Android 16 QPR2에서 기기 오버레이로 Terminal의 gfxstream을 켰다. 한 보도는 Pixel 10의 Vulkan 확장 142개 중 47개만 VM에 닿는다고 적었다. 2026년 Canary 2603 보도는 다른 Pixel에서 VirGL로 그래픽 앱(GIMP, LibreOffice, Chromium, XFCE)을 돌린다고 적는다. 두 보도가 어느 기기에 어느 렌더러를 쓰는지 서로 어긋나서 판정하지 않는다.
- [R21] AVF의 `GpuConfig`와 `DisplayConfig`는 `paravirtualized_devices` 빌드 플래그가 없으면 무시된다. 즉 AVF가 주는 GPU 경로는 기기 빌드에 달렸다.
- [추론] DSA는 virtio-gpu에 기대지 않는다. 게스트의 gfxstream 스트림을 vsock으로 받아 호스트의 gfxstream 렌더러가 호스트 Vulkan으로 그린다(INTENT_legacy D4, 패치 0008과 0003). Android 호스트에서는 그 렌더러를 DSA 앱의 프로세스(INTENT_legacy D25의 렌더러 프로세스에 해당하는 분리된 서비스 프로세스)에 넣고 폰의 Vulkan 드라이버로 그리면 된다. AVF의 GPU 플래그가 필요 없으므로 기기 범위가 GPU 쪽에서는 좁아지지 않는다. gfxstream 렌더러가 Android 위에서 도는 것은 Terminal과 Android 에뮬레이터의 Android 빌드가 이미 보였다. 그 렌더러가 DSA 패치를 얹고 Android NDK로 빌드되는지는 확인하지 않았다.
- [추론] 호스트 창에 결과를 넘기는 길은 렌더러가 `AHardwareBuffer`로 그린 이미지를 태스크 창의 `SurfaceControl`에 붙이는 것이다. Windows의 공유 D3D11 텍스처와 DirectComposition 자리에 해당한다. AVF 자신의 디스플레이 백엔드(`crosvm_android_display_client.cpp`)는 `ANativeWindow`의 lock과 post로 crosvm 버퍼를 복사한다([소스], 발췌). 그 길은 화면 하나이고 복사가 있으므로 DSA의 태스크 창 경로로 쓰지 않는다.

#### 1.4 창: 태스크 하나에 호스트 태스크 하나

- [문서] Android 16에서 데스크톱 창(desktop windowing)이 안정판이 되었다. Android 17부터는 디스플레이마다 데스크톱 모드를 켤 수 있고, 데스크톱 우선 디스플레이에서는 태스크가 기본으로 자유 창으로 열린다. 키보드와 터치패드나 마우스가 함께 연결되면 디스플레이가 데스크톱 우선으로 바뀌고, 외부 디스플레이는 미러링이 아니면 보통 데스크톱 우선이다. 동시에 열 수 있는 데스크톱 태스크 수는 `config_maxDesktopWindowingActiveTasks`로 정하고 문서의 예는 4다.
- [문서] 한 앱이 `FLAG_ACTIVITY_NEW_DOCUMENT`와 `FLAG_ACTIVITY_MULTIPLE_TASK`로 액티비티를 열면 그때마다 새 태스크가 생기고 최근 화면에 따로 보인다.
- [추론] 그래서 C2를 Android 호스트에서 지키는 모양은 이렇다. 게스트 태스크 하나마다 DSA 앱이 문서형 태스크 하나를 열고, 그 태스크의 액티비티가 태스크 이름과 아이콘(`ActivityManager.TaskDescription`)을 게스트 앱의 것으로 두고 `SurfaceView` 하나에 렌더러의 버퍼를 받는다. 데스크톱 우선 디스플레이에서는 이것이 자유 창이 되어 크기 조절, 최대화, 작업 표시줄이 호스트의 것으로 동작한다. 폰 화면에서는 전체 화면과 분할 화면, 최근 화면의 항목이 가장 가까운 것이다. 앱 실행은 `ShortcutManager`의 고정 바로가기로 홈 화면에 둔다(INTENT_legacy D6의 시작 메뉴 자리). INTENT_legacy D21의 "앱마다 작은 실행 파일"에 해당하는 것은 바로가기와 문서형 태스크다.
- [추론] 데스크톱 태스크 수 상한이 기기 설정(예 4)이라, 그보다 많은 안드로이드 창은 호스트가 최소화한다. Windows에서처럼 모든 창이 동시에 보이지 않을 수 있다.
- [추론] IME는 호스트 안드로이드의 키보드다. DSA 액티비티가 `onCreateInputConnection`으로 받은 조합을 지금 Windows의 TSF 경로와 같은 메시지로 게스트의 `InputConnection`에 넣는다(INTENT_legacy D6). 게스트에 키보드 앱을 두지 않는 원칙은 그대로다.

#### 1.5 AVF가 없는 기기

| 길 | 무엇 | 지킬 경계 | 판단 [추론] |
|---|---|---|---|
| root 위의 컨테이너 | Waydroid처럼 LXC와 binderfs. [보도] Waydroid는 binder, binderfs, memfd, PSI가 있는 커널(5.7 이상)을 요구하고 이미지는 LineageOS 기반 Android 13이다. 옛 Twoyi는 root 없는 컨테이너였고 ROM을 공개하지 않았다 | 하이퍼바이저 잃음, 커널은 폰의 것(binder 설정을 DSA가 정하지 못함), 키 약함 | root를 요구하므로 INTENT_legacy D26이 같은 이유로 거절한 길이다(INTENT_legacy D26 "검토한 대안"). 하지 않는다 |
| 커널 인터페이스 런타임(R75) | Twoyi 방식. 호스트가 원래 리눅스라 시스템 콜 대부분을 그대로 넘길 수 있다(R75 추론) | 하이퍼바이저 잃음. 진짜 커널은 폰의 커널이지 DSA의 커널이 아니다. binder 등은 사용자 공간에서 다시 만든다 | 실행은 빠르지만 INTENT_legacy D33의 지킬 경계 둘을 잃는다. Twoyi의 소스는 닫혀 있어 다시 만들어야 한다. 연구로만 남긴다 |
| 지원하지 않음 | AVF 비보호 VM이 있는 기기만 | 모두 지킨다 | 첫 판의 권고 |

#### 1.6 INTENT_legacy D26과의 관계

INTENT_legacy D26의 부품 가운데 이 호스트가 그대로 쓰는 것: 게스트 커널 구성과 이미지 변형, 게스트 쪽 연결 중개, 폰 쪽의 VM 실행과 웨이크 락, 이미지 배포와 갱신. 빠지는 것: USB 전송 계층, PC의 adb 서버, USB 왕복 비용(R21 표의 앱 시작 수백 ms). 더해지는 것: 폰 안의 렌더러, 창, IME, 셸 통합. [추론] 그래서 두 일을 함께 하면 INTENT_legacy D26의 첫 측정(shell에서 VM 부팅)이 이 호스트의 첫 단계도 된다. 순서는 소유자가 정한다.

#### 1.7 정리

- 다시 쓰는 것: 게스트 이미지 전체(arm64 변형), 프로토콜과 코덱(Kotlin 생성 코드는 이미 게스트 에이전트가 쓴다), `dsa/host/core`의 정책(창 크기 페이싱, 메모리 정책, 세션 수명주기, 앱 목록)을 Rust로 Android 앱에 링크, gfxstream 렌더러와 DSA 패치, HAL 클라이언트(게스트 쪽은 그대로, 호스트 쪽 구현은 Android API로 새로).
- 새로 만드는 것: `dsa/host/platform/android/`(VM 실행, `SurfaceControl` 창, IME, 알림, 바로가기, 카메라와 오디오 등 장치를 Android API로), 게스트 쪽 연결 중개(INTENT_legacy D26과 공유), 권한 부여 안내(`pm grant`), Android용 렌더러 빌드.
- INTENT_legacy D33 경계: 하이퍼바이저 지킴(pKVM 비보호 VM), 진짜 커널 지킴(DSA 커널), 키와 신원은 게스트 KeyMint가 그대로다. [추론] 루트 키를 폰의 Android Keystore(가능하면 StrongBox)로 감싸면 Windows보다 강해질 수 있다. 메모리 반환은 기기 설정에 달렸고, 전원과 시간은 폰 배터리와 정면으로 부딪힌다.
- 위험: 일반 앱은 `pm grant` 한 번이 필요하다. 숨은 API와 안정되지 않은 AIDL은 APEX 갱신으로 바뀐다. 기기 범위가 좁고 Snapdragon이 빠진다. 데스크톱 태스크 수 상한. 폰 배터리와 발열. 폰의 lmkd가 crosvm을 죽일 수 있다(R21 확인하지 못한 것).
- **첫 실험.** 지원 폰 하나(Pixel 8 이후나 Exynos 2600)에서 `pm grant`한 시험 앱이 DSA arm64 커널과 이미지로 비보호 VM을 부팅하고, 게스트의 gfxstream 스트림을 앱 프로세스의 렌더러가 받아 `SurfaceView` 하나에 설정 앱 한 화면을 그린다. 증명하는 것: 일반 앱 권한으로 VM 부팅이 되는지, AVF GPU 플래그 없이 폰 GPU로 DSA 그래픽 경로가 서는지, 그리고 그때의 부팅 시간, 프레임 시간, 쉬는 상태의 메모리 반환(`memory_reclaim`)이다.

### 2. iOS와 iPadOS 호스트

#### 2.1 하이퍼바이저

- [보도] ztcl 이슈 #544(2026-11 말)는 Xcode 27.0의 iOS와 iPadOS SDK에 Hypervisor.framework도 Virtualization.framework도 없다고 적는다. macOS의 `com.apple.security.hypervisor` 같은 iOS용 권한도, Apple이 그것을 주는 절차도 없다. [문서] UTM의 구조 문서도 "This framework is not available on iOS"라고 적는다.
- [보도] iOS 14.5부터 16.3까지는 비공개 권한 `com.apple.private.hypervisor`로 M1 이후 iPad에서 하이퍼바이저를 쓸 수 있었고, UTM은 TrollStore용 `UTM.HV.ipa`로 그것을 썼다. Husk 이슈와 UTM의 확인에 따르면 iOS 16.4에서 XNU의 하이퍼바이저 지원이 빠졌다. [문서] TrollStore README의 지원 범위는 14.0 beta 2부터 16.6.1, 16.7 RC, 17.0이고 그 뒤는 새 CoreTrust 버그가 없으면 지원하지 않는다.
- [보도] cloverfield11의 정적 분석은 iOS 26 커널에 하이퍼바이저 코드가 있다고 주장한다. Apple의 발표가 아니고 위 SDK 확인과 어긋나므로 근거로 쓰지 않는다.
- 판단: **App Store와 일반 사이드로딩에서 iOS의 하이퍼바이저는 없다.** 지킬 경계의 첫째를 iOS는 허락하지 않는다.

#### 2.2 JIT

- [보도] App Store 앱은 실행 중 코드를 만들 수 없다. UTM SE(2024-07 App Store 승인)는 그래서 QEMU의 TCTI(threaded interpreter)를 쓴다. 한 개인 측정은 JIT를 잃는 비용을 TCI에서 3.3~5.2배로 재고, TCTI의 상한을 약 4배로 보며 UTM이 밝힌 3.5~6.7배와 맞는다고 적었다. UTM의 수치 자체는 확인하지 못했다.
- [보도] 사이드로딩 앱은 디버거를 붙여 JIT를 얻는다(StikDebug, iOS 17.4 이후, `get-task-allow`로 서명한 앱만). iOS 26의 Trusted Execution Monitor(TXM)가 이 길을 좁혔고, 쓰기 가능했던 페이지가 실행 권한을 잃는 제약이 보고되었다. iOS 26.4에서는 오프라인 JIT가 깨졌다는 보도(2026-03-26)와 StikDebug 3.1이 고쳤다는 보도가 엇갈린다. 판정하지 않는다.
- [문서] EU의 대체 브라우저 엔진은 BrowserEngineKit의 웹 콘텐츠 확장만 `com.apple.security.cs.allow-jit`를 가진다. 호스트 앱은 `com.apple.developer.web-browser`와 `com.apple.developer.web-browser-engine.host`를 받아야 하는 진짜 브라우저여야 한다. [추론] DSA가 이 권한으로 안드로이드 코드를 JIT하는 것은 그 목적(웹 콘텐츠)을 벗어나고, EU에서만 된다. 쓰지 않는다. `dynamic-codesigning`에 대한 공식 자료는 찾지 못했다(Apple 권한 문서와 위 페이지의 발췌를 보았다).

#### 2.3 배포 규칙

- [보도] 2024-08 Apple은 4.7을 고쳐 PC 에뮬레이터 앱도 게임을 내려받게 할 수 있다고 적었다. Apple은 UTM SE를 EU 대체 마켓에서는 2.5.2(실행 코드 설치)로 거절하며 "4.7은 App Store 앱에만 적용되는 예외"라고 했다. 2026년에도 4.7과 2.5.2로 거절된 사례가 개발자 포럼에 있다(스레드 823129).
- [추론] 사용자가 APK를 설치해 그 코드가 돈다는 것은 2.5.2의 "다운로드한 실행 코드"에 걸리고, 4.7의 에뮬레이터 예외로 들어가야 한다. 4.7은 인터프리트만 허락하는 것으로 읽힌다(JIT 권한이 없다). 그래서 App Store판은 UTM SE와 같은 인터프리터 판이 상한이다.
- [보도] Twoyi의 iOS판은 TestFlight에서 내려졌다고 만든 이가 적었다(weishu의 X 글). R75대로 Twoyi iOS는 시스템 코드를 빌드 때 ARM64 네이티브로 번역하고 나머지는 인터프리터로 돌린다. iPad mini(A17 Pro)에서 부팅 1.68~1.74초다.

#### 2.4 iOS에서 가능한 세 길

| 길 | 무엇이 돈다 | 지킬 경계 | 비용 [추론] |
|---|---|---|---|
| A. 시스템 에뮬레이션 | UTM SE처럼 QEMU TCTI가 DSA의 arm64 커널과 이미지 전체를 인터프리트 | 진짜 커널 지킴. 하이퍼바이저는 앱 샌드박스와 에뮬레이터 경계가 대신한다 | 커널과 ART 코드까지 모두 인터프리트한다. JIT 대비 약 4배 느린 것에 더해 네이티브 대비로는 그보다 훨씬 느리다(QEMU TCG 자체의 비용). x86_64 이미지는 전 시스템 x86 에뮬레이션이라 더 느리다. arm64 이미지만 후보다 |
| B. 커널 인터페이스 런타임 | Twoyi 방식. 시스템 코드를 빌드 때 ARM64로 미리 번역(같은 ARM64라 번역이 거의 없다), 앱이 설치 뒤 만드는 코드는 인터프리터 | 하이퍼바이저와 진짜 커널을 모두 잃는다. iOS에는 fork, 다른 프로세스의 mmap, binder가 없어 한 프로세스 안에서 다시 만들어야 한다 | 소스가 닫혀 있어 처음부터 만든다. App Store 배포는 Twoyi도 막혔다 |
| C. 원격 게스트의 창 호스트 | 게스트는 Mac, PC, 지원 Android 폰의 DSA VM에서 돌고, iPad는 창, 입력, IME, 렌더러만 맡는다(INTENT_legacy D26을 뒤집은 모양) | 게스트 쪽에서 셋 다 지킨다 | 게스트가 늘 켜져 있는 다른 기기가 필요하다. gfxstream 동기 호출이 네트워크 왕복을 탄다(R21의 USB 추정과 같은 계열, Wi-Fi는 더 크고 흔들린다) |

- [추론] B는 ARM64 iPad가 ARM64 안드로이드를 돌린다는 점에서 A보다 수십 배 빠를 수 있지만, D33이 지키기로 한 두 경계를 버린다. 그리고 앱이 실행 중 만드는 코드(ART의 JIT, JavaScript 엔진, 게임 엔진)는 인터프리트된다. ART는 설치 때 AOT 컴파일을 하므로, 그 AOT 결과를 다시 인터프리트하느냐 미리 번역하느냐가 성능을 가른다. 설치 뒤 기기에서 번역한 코드를 실행하는 것도 JIT와 같은 제약(서명되지 않은 실행 페이지)을 받는다.
- [추론] C는 원격 데스크톱 앱과 같은 자리라 App Store의 다운로드 코드 규칙에 걸리지 않을 가능성이 높다. 원격 클라이언트 앱에 대한 가이드라인 문구는 이번에 다시 읽지 않았다.

#### 2.5 창과 수명

- [문서] iPadOS는 한 앱의 여러 창을 장면(`UIWindowScene`)으로 연다. 새 창은 `UIApplication.requestSceneSessionActivation`으로 요청한다. iOS 26에서 UIScene 수명주기가 곧 필수가 된다는 경고가 나온다(TN3187).
- [보도] iPadOS 26의 창 앱(Windowed Apps)이나 Stage Manager에서는 장면 하나가 창 하나다. 닫은 창 일부가 `openSessions`에 남는다는 보고, iPadOS 26 베타에서 `openWindow()`의 배치가 바뀌었다는 보고가 있다.
- [추론] 그래서 C2에 가장 가까운 것은 게스트 태스크마다 장면 하나다. iPhone은 한 번에 한 장면만 보이므로 최근 화면의 앱 하나 안에서 태스크를 고르는 모양이 된다. 앱마다 홈 화면 아이콘은 iOS가 허락하지 않는다(INTENT_legacy D21의 실행 파일 자리). 단축어나 홈 화면 웹 클립이 대안이고 확인하지 않았다.
- [추론] iOS는 화면에 없는 앱을 곧 멈춘다. 백그라운드 실행은 `BGTaskScheduler` 같은 짧은 작업과 오디오, 위치처럼 정해진 종류만 허락한다(Apple의 백그라운드 실행 문서, 이번에 다시 읽지 않음). 그래서 A와 B에서는 INTENT_legacy D33의 목표인 "항상 켜져 있는 안드로이드"가 서지 않는다. 앱이 화면에서 사라지면 안드로이드의 알람, 동기화, 푸시가 멈춘다. C에서만 게스트가 다른 기기에서 계속 돈다.

#### 2.6 정리

- 다시 쓰는 것: A와 B는 게스트 이미지(arm64, B는 커널 없이), 프로토콜. C는 그에 더해 macOS 호스트의 렌더러 경로(MoltenVK는 iOS도 지원한다, [추론]), `dsa/host/core`, 프로토콜, 게스트 전체.
- 새로 만드는 것: `dsa/host/platform/ios/`(UIKit 장면, Metal 레이어, UIKit 텍스트 입력, 알림). A는 TCTI 위의 시스템 에뮬레이터 통합. B는 런타임 전체. C는 네트워크 전송 계층(INTENT_legacy D26의 USB 전송과 같은 추상화 뒤), 게스트 기기 찾기와 짝짓기, 암호화된 연결.
- INTENT_legacy D33 경계: A는 진짜 커널만 지키고 하이퍼바이저는 에뮬레이터 경계로 대신한다. B는 둘 다 잃는다. C는 모두 지킨다. 키와 신원은 셋 다 게스트 KeyMint다. [추론] A와 B에서는 루트 키를 Secure Enclave로 감쌀 수 있다.
- 위험: A는 느려서 쓸 수 없을 수 있다. B는 App Store가 막은 선례(Twoyi)와 거대한 구현량. C는 네트워크 왕복과 "iOS 호스트"라 부를 수 있는지의 문제(안드로이드는 iPad에서 돌지 않는다).
- **첫 실험.** C를 먼저 본다. DSA의 macOS 호스트 렌더러(gfxstream과 MoltenVK)와 창 하나를 iPadOS용으로 빌드하고, 같은 LAN의 Mac에서 도는 DSA 게스트에 Wi-Fi로 붙어 설정 앱 한 화면과 앱 시작을 그린다. 증명하는 것: macOS 호스트 코드가 iPadOS로 얼마나 옮겨지는지, 그리고 R21이 USB에서 추정한 동기 호출 왕복이 Wi-Fi에서 앱 시작과 프레임 시간에 얼마를 더하는지다. A의 비용은 따로, UTM SE에서 DSA arm64 커널이 init까지 가는 시간을 한 번 재면 안다.

### 3. WebAssembly 호스트

#### 3.1 브라우저 안의 리눅스 커널

- **unkernel.** [보도] 리눅스 7.3.4에 패치를 얹은 커널이다. `arch/wasm` 이식은 Joel Severin의 linux-wasm을 바탕으로 한다. 커널과 aarch64 CPU 에뮬레이터 kwemu(Zig)를 한 `unkernel.wasm` 모듈로 빌드한다. kwemu는 커널 안에서 돌며 커널의 페이지 표를 소프트웨어로 해석한다(소프트웨어 MMU). 그래서 메모리 관리는 진짜 리눅스 코드가 한다. 에뮬레이트하는 것은 사용자 공간뿐이고 프로그램은 aarch64 바이너리여야 한다. Alpine과 Debian 패키지가 그대로 돈다. x86_64는 box64나 qemu-user가 한 겹 더 필요하다. 제3자 해설은 fork, mmap, COW, 공유 메모리, 스레드, 시그널이 하드웨어에서처럼 동작한다고 적는다. npm 판은 0.3.0이다.
- **측정.** [보도] README는 Node에서 2026-11-14에 잰 fork+exit+wait가 약 57~60 µs로 네이티브(약 70~73 µs)보다 빠르고 qemu-system(1.1 ms 넘음)보다 훨씬 빠르다고 적는다. `getppid`는 약 172 ns다. 순수 계산은 더 느리다고 적되 배수는 발췌에 없었다. fork 수치는 지금의 aarch64가 아니라 예전 riscv64 사용자 공간에서 잰 것이다. 미러끼리 수치(57과 60, 70과 73)와 페이지 표 형식(Sv48과 Sv39)이 어긋난다. 판정하지 않는다.
- **브라우저 조건.** [보도] 웹 어셈블리에는 스택 전환이 없어서 작업 전환에 JSPI(`WebAssembly.Suspending`)를 쓴다. README의 브라우저는 Chrome과 Edge 137 이후, Firefox 153 이후, Safari 27 이후다. unkernel.dev는 `Cross-Origin-Opener-Policy: same-origin`과 `Cross-Origin-Embedder-Policy: require-corp`로 `SharedArrayBuffer`를 얻는다. [문서] Chrome은 JSPI를 137(2025-05-27)에 냈다. Mozilla의 출시 의향(2026-06-10)은 Firefox 153부터 기본으로 켠다고 적는다. Safari의 출시는 2차 자료(27 베타)뿐이다.
- **linux-wasm.** [보도] Joel Severin이 2025-11-01 LKML에 약 2년 걸린 이식을 올렸다. Phoronix는 Chrome에서 쉽게 죽는 안정성 문제를 보도했다. 성능 수치는 찾지 못했다(LKML 발췌, LWN, Phoronix, Habr 요약을 보았다).
- **v86.** [보도] x86을 실행 중 WebAssembly로 번역한다. 에뮬레이트하는 CPU는 Pentium 4 수준이고 64비트 확장과 멀티코어가 없다. Android-x86은 4.4-r2까지 시험했다. [추론] DSA는 64비트만 돌리므로(INTENT_legacy D29) 대상이 아니다.
- **Twoyi Web.** [보도] run.twoyi.app은 Android 13을 탭 안에서 돌린다. 런타임을 WebAssembly로 컴파일하고 안드로이드의 ARM64 코드를 돌리며 그래픽은 WebGL2다. WebAssembly 스레드(`SharedArrayBuffer`)와 WebGL2가 필요하고 Chrome과 Edge를 적는다. 네트워크가 없고 새로고침하면 데이터가 없어진다. 처음 받은 시스템은 캐시된다. 만든 이는 처음 30초 걸리던 부팅을 1초로 줄였다고 적었다. R75대로 커널 인터페이스 런타임이며 리눅스 커널이 없다.
- **BrowserLinux 이슈 #6.** [보도] unkernel 위에 안드로이드 게스트(AOSP나 Cuttlefish 이미지)를 올려 달라는 요청이다. Android Common Kernel 빌드에 binder와 memfd가 필요하고, 브라우저가 줄 수 없는 저메모리 처리, wakelock, suspend를 다뤄야 하며, 지금 기본인 512 MiB와 vCPU 하나 대신 2~4 GiB와 여러 vCPU가 필요하고, 화면 보기에 멀티터치가 필요하다고 적는다. 상태와 댓글은 확인하지 못했다.

#### 3.2 안드로이드 이미지가 거기서 필요로 하는 것

| 필요한 것 | unkernel에서 [추론] |
|---|---|
| binder, binderfs | 아키텍처와 무관한 드라이버라 DSA의 `android.config` 조각을 `arch/wasm` 커널에 넣으면 빌드될 것으로 본다. binder는 커널이 다른 프로세스의 주소 공간에 페이지를 매핑하는데, 소프트웨어 MMU가 그 경로(`vm_insert_page` 계열)를 지원하는지 확인해야 한다 |
| memfd, 공유 메모리 | 해설이 공유 메모리와 COW를 적으므로 될 것으로 본다 |
| arm64 사용자 공간 | kwemu가 aarch64 사용자 공간을 돌리므로 DSA의 arm64 이미지가 맞다. x86_64 이미지는 맞지 않는다 |
| 메모리 | wasm32 메모리 하나는 4 GiB가 상한이다. [문서] Memory64는 Chrome 133과 Firefox 134에서 나왔고 Safari는 iOS 26.5까지 지원하지 않는다(WebKit 버그 300538 열림). 안드로이드의 2~4 GiB는 상한에 붙는다 |
| 여러 CPU | Web Worker와 `SharedArrayBuffer`가 vCPU 자리다. unkernel의 SMP 지원은 발췌에서 확인하지 못했다(README와 docs.unkernel.dev 발췌를 보았다) |
| 성능 | 커널은 WebAssembly로 컴파일되어 엔진의 JIT를 받지만, ART가 만든 aarch64 코드와 모든 네이티브 라이브러리는 kwemu가 해석한다. "순수 계산은 더 느리다"의 배수가 바로 안드로이드 앱 속도다. Twoyi처럼 시스템 이미지의 aarch64 코드를 빌드 때 WebAssembly로 미리 번역하면 줄일 수 있다(R75의 추론) |

#### 3.3 그래픽, 저장소, 네트워크

- **그래픽.** [문서] WebGPU는 Chrome과 Edge(목록은 144), Firefox 141(Windows), Safari 26(macOS, iOS, iPadOS, visionOS)에 있고, Android의 Chrome은 121부터 Android 12 이상의 Qualcomm과 ARM GPU에서 된다. Linux와 Firefox Android는 2026년 진행 중이다. [추론] 브라우저에는 Vulkan이 없다. DSA의 그래픽 경로(게스트 Vulkan을 gfxstream으로 원격)를 지키려면 호스트 쪽에서 Vulkan 호출을 WebGPU 위에서 실행하는 구현이 필요하다. INTENT_legacy D4는 wgpu를 "Vulkan을 받는 구현이 아니라 그 위의 API"라는 이유로 거절했고, 같은 문제가 WebGPU에도 있다. 완성된 오픈 소스 Vulkan-on-WebGPU 구현은 찾지 못했다. Twoyi Web은 WebGL2로 그리므로 OpenGL ES 쪽을 잇는 것으로 보인다. 이 호스트에서는 INTENT_legacy D4의 "그래픽 경로는 하나"가 가장 크게 시험받는다.
- **저장소.** [문서] OPFS는 IndexedDB와 같은 쿼터를 따르고 `navigator.storage.estimate()`로 본다. 동기 접근 핸들은 Worker에서 쓴다. 최선 노력 저장소는 브라우저가 지울 수 있고 `navigator.storage.persist()`가 허락되면 사용자가 지울 때만 지운다. 허락 여부는 브라우저가 상호작용과 PWA 설치 여부로 정한다. 예전 Safari는 오리진에 처음 1 GiB를 주고 넘으면 묻는다. Safari의 동기 핸들 버그 보고(0바이트로 읽힘)는 날짜가 없다. [추론] `/data`를 OPFS 위의 블록 장치로 두면 INTENT_legacy D31의 "쓰는 만큼만"은 자연스럽지만, 지워질 수 있는 저장소에 사용자 데이터를 두는 위험이 있다.
- **네트워크.** [문서] 보통 웹 페이지는 HTTP, WebSocket, WebRTC만 쓴다. TCP와 UDP 소켓은 Chrome의 Direct Sockets이고, Isolated Web App에서만 되며 `direct-sockets`와 `cross-origin-isolated` 권한 정책이 필요하다. 서버 소켓과 멀티캐스트 UDP(mDNS)도 있다. [추론] 일반 웹 페이지에서는 중계 서버가 있어야 안드로이드가 인터넷에 닿는다. 중계 서버는 비용이고 사용자의 모든 트래픽이 지나가는 곳이라 개인 정보 문제다. Isolated Web App이면 중계 없이 되지만 Chrome 계열에서만 된다. Twoyi Web이 네트워크를 빼 둔 것도 이 때문으로 보인다.

#### 3.4 창

- [추론] 같은 오리진에서 `window.open`으로 연 팝업은 같은 브라우징 컨텍스트 그룹에 남을 수 있어(COOP `same-origin`은 다른 오리진과의 관계만 끊는다), 게스트 태스크마다 팝업 창 하나를 열고 그 창의 캔버스에 그 태스크를 그릴 수 있다. 설치한 PWA라면 창마다 주소 표시줄이 작아지고 작업 표시줄에 앱처럼 보인다. 여러 모니터의 배치는 Chrome의 Window Management API로 할 수 있다. 팝업 차단, 창 위치와 크기를 페이지가 정하지 못하는 제약, 앱마다 다른 작업 표시줄 아이콘을 줄 수 없는 점이 C2와의 거리다. 탭 하나에 모두 그리는 것은 C2가 거절한 "폰 모양 창"에 가깝다.

#### 3.5 정리

- 다시 쓰는 것: 게스트 이미지(arm64), DSA 커널 설정 조각(binder, binderfs, memfd)을 `arch/wasm` 커널에, 프로토콜 코덱(Rust 생성 코드는 wasm32로 빌드될 것으로 본다, `dsa-transport`의 인메모리 전송이 탭 안의 연결 자리), `dsa/host/core`의 정책 일부(운영체제 API를 부르지 않는 부분. 지금 의존성 `ed25519-dalek`, `chacha20poly1305`, `getrandom`(wasm에서는 `js` 기능 필요), `serde`, `png`는 wasm32를 지원한다고 알려져 있으나 빌드로 확인하지 않았다).
- 새로 만드는 것: `dsa/host/platform/web/`(팝업 창, 캔버스, 입력, IME는 브라우저의 `<input>`이나 EditContext로), 게스트 장치를 브라우저 API로 잇는 HAL 호스트 쪽(오디오는 Web Audio, 카메라는 getUserMedia, 위치는 Geolocation), Vulkan 원격의 실행기(WebGPU 위), 저장소 블록 장치(OPFS), 네트워크 중계나 Direct Sockets.
- INTENT_legacy D33 경계: 하이퍼바이저는 브라우저 샌드박스와 WebAssembly의 메모리 안전성이 대신한다. [추론] 남의 앱 코드가 사용자 계정에 닿지 않게 하는 벽이라는 목적은 브라우저 샌드박스가 오히려 강하게 지킨다. 진짜 커널은 unkernel이면 지킨다(Twoyi Web은 잃는다). 키와 신원은 하드웨어 키 저장소가 없어 약하다(OPFS에 둔 키). 전원과 시간: 탭을 닫으면 안드로이드가 꺼지고, 뒤에 있는 탭은 브라우저가 늦춘다. INTENT_legacy D33의 "항상 켜져 있는 안드로이드"는 서지 않는다.
- 위험: 4 GiB 메모리 상한과 Safari의 Memory64 부재, 사용자 공간 해석의 속도, Vulkan 경로가 없음, 네트워크 중계, 지워질 수 있는 저장소, unkernel이 아주 새로운 프로젝트(npm 0.3.0)라는 점.
- **첫 실험.** DSA 커널 설정 조각을 unkernel의 `arch/wasm` 커널에 넣어 빌드하고, Chrome에서 그 커널 위에 DSA arm64 이미지의 `servicemanager`와 binder 시험 프로그램(aarch64)을 돌려 binder 트랜잭션 왕복 시간과 단순 계산의 네이티브 대비 배수를 잰다. 증명하는 것: 진짜 리눅스 커널을 지키는 브라우저 호스트가 binder 수준에서 서는지, 그리고 안드로이드 앱 속도의 하한이다. 그래픽과 네트워크는 이것이 선 뒤에 본다.

### 4. 견주기

| | Android 호스트 | iOS와 iPadOS 호스트 | WebAssembly 호스트 |
|---|---|---|---|
| 하이퍼바이저 | 지킴(pKVM 비보호 VM, 지원 칩만) | 없음. App Store와 사이드로딩 모두 | 없음. 브라우저 샌드박스가 대신한다 |
| 진짜 리눅스 커널 | 지킴(DSA 커널) | 시스템 에뮬레이션(A)만 지킨다 | unkernel이면 지킴, Twoyi 방식이면 잃음 |
| 키와 신원 | 게스트 KeyMint, 폰 키 저장소로 감쌀 수 있다(추론) | 게스트 KeyMint, Secure Enclave로 감쌀 수 있다(추론) | 약함 |
| 항상 켜져 있음 | 웨이크 락과 배터리가 부딪힌다 | A와 B는 안 된다. C는 게스트 기기가 맡는다 | 안 된다(탭 수명) |
| CPU 속도 | 네이티브(arm64) | A는 인터프리트, B는 미리 번역과 인터프리트, C는 게스트 기기 | 커널은 엔진 JIT, 사용자 공간은 해석 |
| 그래픽 | 폰 Vulkan, DSA 경로 그대로(추론) | MoltenVK, macOS 경로(추론) | Vulkan 없음. WebGPU 위의 실행기가 새로 필요 |
| C2 창 | 데스크톱 모드에서 자유 창, 폰에서는 태스크 | iPadOS 장면 하나씩, iPhone은 한 장면 | 팝업 창이나 PWA 창 |
| 배포 | Play(사용자가 `pm grant` 한 번) | A는 App Store 4.7 예외, B는 막힌 선례, C는 원격 클라이언트 | 웹 페이지나 Isolated Web App |
| DSA에서 다시 쓰는 양 | 많다(INTENT_legacy D26과 공유) | C에서 많다(macOS 호스트) | 게스트와 프로토콜, core 일부 |
| 첫 실험 | 시험 앱이 VM 부팅과 폰 GPU 렌더러로 한 화면 | iPadOS 창 호스트를 LAN의 Mac 게스트에 | unkernel에 DSA 커널 설정, binder 왕복과 계산 배수 |

### 5. 확인하지 못한 것

- 웹 페이지 전체. 모두 검색 발췌로 읽었다. 특히 App Review Guidelines 2.5.2와 4.7의 현재 문구, unkernel README의 전체 표와 SMP, iPadOS 26 창 API의 공식 설명, Apple의 백그라운드 실행 문서는 다시 열어 확인해야 한다.
- 2026년 기준 비보호 VM 기기 목록의 공식 문서.
- Pixel에서 Terminal의 그래픽이 gfxstream인지 VirGL인지(두 보도가 어긋난다).
- unkernel의 페이지 표 형식(Sv48과 Sv39)과 fork 수치의 미러 간 차이.
- iOS 26.4 이후 디버거 JIT의 상태.
- Safari의 JSPI 출시 판.
- gfxstream 렌더러와 DSA 패치가 Android NDK와 iOS로 빌드되는지, `dsa/host/core`가 wasm32로 빌드되는지. 이 조사는 빌드하지 않았다.

### 6. 소유자에게 묻는 것

1. Android 호스트에서 사용자가 한 번 `pm grant`(USB나 무선 디버깅)를 하는 설치를 받아들이는가. 받아들이지 않으면 OEM 협조나 사용자 정의 ROM만 남는다.
2. iOS에서 "원격 게스트의 창 호스트"(길 C)를 iOS 호스트로 인정하는가. 안드로이드는 iPad가 아니라 Mac, PC, 지원 Android 폰에서 돈다.
3. WebAssembly 호스트가 INTENT_legacy D33의 "항상 켜져 있는 안드로이드"를 지킬 수 없다는 것을 받아들이는가. 받아들이면 그 호스트의 목표(체험판, 데모, 가벼운 사용)를 따로 정해야 한다.
4. WebAssembly 호스트에서 Vulkan을 WebGPU 위에서 실행하는 구현을 만드는 것이 INTENT_legacy D4("그래픽 경로는 하나")에 맞는가, 아니면 그 호스트에 한해 다른 경로를 허락하는가.
5. 세 호스트와 INTENT_legacy D26의 순서.

### 결정

없다. 이 절은 INTENT, SPEC, PROJECT를 바꾸지 않는다.

## R77. servicemanager가 HAL을 다시 부를 수 있는가: Android 16과 17의 등록 알림 규칙 (FR-3, FR-26, PR-4)

**질문.** hwcomposer가 `dsa-channeld`를 1초 타이머로 찾지 않고 공유 클라이언트(`dsa/guest/channel_link/`)를 쓰면, 데몬의 서비스가 등록될 때마다 servicemanager가 `AServiceManager_registerForServiceNotifications`의 콜백(`IServiceCallback.onRegistration`, 단방향 binder 호출)으로 hwcomposer를 부른다. hwcomposer의 SELinux 도메인(`hal_graphics_composer_default`)이 그 호출을 받을 수 있는가. 같은 공유 클라이언트를 쓰는 다른 HAL 도메인은 어떤가.

**기준.** 소스만 읽었다(2026-12-07). AOSP `platform/system/sepolicy`의 `android16-release`, `android16-qpr2-release`, `android17-release`와 Cuttlefish(`device/google/cuttlefish`)의 `shared/sepolicy`, `shared/graphics/sepolicy`를 같은 세 브랜치에서 받았다. 이미지가 쓰는 빌드(`dsa/guest/image/inputs.json`)의 정책 파일을 직접 열지는 않았다.

### 찾은 것

1. SELinux는 단방향 호출도 보내는 쪽에서 받는 쪽으로의 `binder call`로 검사한다. 콜백은 servicemanager가 클라이언트를 부르는 것이므로 `allow servicemanager <클라이언트> (binder (call))`가 있어야 한다.
2. 그 규칙을 주는 것은 `binder_use(<도메인>)` 매크로뿐이다(`public/te_macros`, 세 브랜치 모두 "Allow servicemanager to send out callbacks"). `private/servicemanager.te`는 모든 도메인에 `transfer`만 준다. `binder_call(<도메인>, servicemanager)`는 그 도메인이 servicemanager를 부르는 규칙이고, 반대 방향으로는 `transfer`만 준다.
3. 세 브랜치에서 `binder_use`를 직접 쓴 HAL 도메인 가운데 DSA의 HAL이 도는 것은 `hal_gnss_server`(`private/hal_gnss.te`)뿐이다. `hal_graphics_composer`(`private/hal_graphics_composer.te`), `hal_power`(`private/hal_power.te`)는 `binder_call(..._server, servicemanager)`만 있다. `halserverdomain`에는 `hwbinder_use`만 있다. Cuttlefish의 composer 정책은 `vndbinder_use(hal_graphics_composer_default)`만 더한다. health와 블루투스는 아래 6에서 바로잡는다(처음 판단은 직접 쓴 `binder_use`만 찾아서 둘을 빠뜨렸다).
4. hwcomposer가 서비스를 찾는 규칙(`hal_graphics_composer_server dsa_channel_service (service_manager (find))`)과 데몬을 부르는 규칙은 이미 `channeld.cil`에 있다. servicemanager는 등록 알림을 `find`와 같은 판정으로 허락하므로 이것으로 충분하다.
5. hwcomposer의 링크용 스텁(`dsa/guest/hwcomposer/binder_ndk_platform_stub.c`)에는 `AServiceManager_registerForServiceNotifications`와 `AServiceManager_NotificationRegistration_delete`가 이미 있다. GNSS와 전원 HAL의 CMake도 같은 파일을 쓴다.
6. (추가 확인, 2026-12-07) `wakelock_use` 매크로(`public/te_macros`)는 세 브랜치 모두 안에서 `binder_use($1)`를 부른다. `private/hal_health.te`에 `wakelock_use(hal_health_server)`, `private/hal_bluetooth.te`에 `wakelock_use(hal_bluetooth)`가 있다. 그래서 health와 블루투스 HAL은 플랫폼에서 이미 콜백 규칙을 받는다. AOSP가 릴리스마다 둔 컴파일된 정책(`prebuilts/api/202504/202504_plat_sepolicy.cil`(16), `prebuilts/api/202604/202604_plat_sepolicy.cil`(17), `android17-release`에서 받음)에서 확인했다.

   | servicemanager에서 HAL로 | 16 (202504) | 17 (202604) |
   |---|---|---|
   | `hal_gnss_server` | `call transfer` | `call transfer` |
   | `hal_health_server` | `call transfer` | `call transfer` |
   | `hal_bluetooth`(서버 도메인이 갖는 속성) | `call transfer` | `call transfer` |
   | `hal_bluetooth_server` | `transfer`만 | `transfer`만 |
   | `hal_power_server` | `transfer`만 | `transfer`만 |
   | `hal_graphics_composer_server` | `transfer`만 | `transfer`만 |

   콜백이 막히는 것은 전원 HAL(`dsa-power`)과 hwcomposer뿐이다. 같은 바이너리 묶음의 `dsa-health`는 같은 공유 클라이언트를 쓰지만 플랫폼 규칙으로 콜백을 받는다.
7. (추가 확인) `frameworks/native`의 `android16-release`, `android17-release`에서 servicemanager(`cmds/servicemanager/ServiceManager.cpp`)는 등록 요청을 `canFindService`(SELinux `find`)로만 판정하고, 알림은 `dispatchRegistrationCallbacks`에서 `callback->onRegistration(...)`의 결과를 보지 않고 보낸다. 그래서 콜백이 SELinux에 거부되어도 servicemanager와 HAL 어느 쪽 로그에도 그 사실이 남지 않는다. 남는 것은 커널의 `avc: denied` 한 줄뿐이고, 데몬이 등록될 때마다 한 번이다. NDK 쪽(`libs/binder/ndk/service_manager.cpp`)의 콜백은 libbinder 안의 `RegistrationWaiter`(`BnServiceCallback`)이므로 HAL이 vendor 프로그램이어도 binder 안정성 검사(`BpBinder::transact`)에는 걸리지 않는다.

### 결정과 구현

`channeld.cil`에 `(allow servicemanager hal_graphics_composer_server (binder (call transfer)))`를 더한다. 두 릴리스 모두 `servicemanager`와 `hal_graphics_composer_server`를 선언하므로 같은 줄이 둘 다에 맞는다. `test_make_image.py`의 `test_fr3_servicemanager_may_tell_the_hwcomposer_the_daemon_is_registered`가 릴리스마다 이 사실을 적고, `check-image.py`는 만든 이미지의 정책에 그 줄이 없으면 거절한다.

### 남은 것

- (처음 판단, 위 6으로 바로잡음) 전원, health, 블루투스 HAL 모두 콜백 규칙이 없다고 보았다. 실제로 없는 것은 전원 HAL뿐이다.
- 후속 결정(`feat/hal-callback-policy`): 이미지 정책이 공유 클라이언트를 빌드하는 모든 HAL의 도메인에 콜백 규칙을 직접 준다. `power.cil`에 `hal_power_server`(고침)와 `hal_health_server`, `bluetooth.cil`에 `hal_bluetooth_server`, `gnss.cil`에 `hal_gnss_server`. health, 블루투스, GNSS의 줄은 플랫폼 규칙과 겹치지만, 플랫폼 매크로가 어떻게 쓰였는지에 기대지 않으려는 것이다(이번에 매크로를 거쳐 주는 규칙을 놓쳐 판단이 틀렸다). 같은 allow 줄이 두 번 있어도 컴파일된 정책은 받아들인다(AOSP의 202504 정책에도 `(allow servicemanager audioserver (binder (call transfer)))`가 두 번 있다). `make-image.py`의 `CHANNEL_CALLBACK_HALS`가 프로그램, 도메인, 정책 파일을 적고, `test_fr3_fr26_pr4_servicemanager_may_tell_every_channel_hal_the_daemon_is_registered`가 `dsa/guest/*/CMakeLists.txt`에서 공유 클라이언트를 빌드하는 프로그램을 찾아 모두 규칙이 있는지 본다. `check-image.py`는 만든 이미지의 정책에 다섯 줄 중 하나라도 없으면 거절한다.
- 실기 확인: 전원 HAL의 거부는 `avc: denied { call } ... scontext=u:r:servicemanager:s0 tcontext=u:r:hal_power_default:s0 tclass=binder`로, 데몬이 등록될 때 한 번만 남는다(위 7). Development build 83(Android 17)에서 `dsa-power`가 부팅부터 "the control channel daemon is not there"만 남겼고 logcat에서 그 줄은 찾지 못했다. 한 번뿐인 줄이 logcat 버퍼에서 밀려났는지, 다른 까닭인지는 확인하지 않았다.
- 실기 확인: 설치한 빌드에서 `logcat -s dsa-hwcomposer`가 `waiting for the service manager to report ...` 뒤 `subscribed to the control channel`을 남기고, `dsa-channeld`를 죽였을 때 1초를 기다리지 않고 다시 구독하며, `avc: denied`에 `servicemanager`가 주체인 `call`이 없는지 본다.

## R78. `/data`의 크기: 볼륨 크기 ext4, 패스스루, 쓰는 만큼 키우는 ext4 (SPEC_legacy NFR-9, INTENT_legacy D31)

- 확인한 판: 게스트 커널 `linux-msft-wsl-6.18.64.1`의 `fs/ext4`, AOSP `main`과 `android16-release`의 fs_mgr, vold, `mke2fs.conf`, 프레임워크의 저장소 서비스. 2026-12-10.
- 방법: 원문을 읽고 온디스크 형식에서 셈했다. PC 측정은 아래 "잴 것"에 남았다.
- 볼륨 크기 ext4(1.1.0까지): fs_mgr는 늘 `-I 512`로 포맷하고 `inode_ratio`는 16384다. 그래서 inode 표가 블록의 3.1%이고 933 GiB에서 29.13 GiB다. 예약 블록은 `reserved_ratio = 1.0`으로 1%(9.3 GiB)이고, fstab에 `reserved_size`가 없어 그대로 남는다. 볼륨에 없는 공간을 쥐는 예약 파일이 810 GiB였다.
- 패스스루: fscrypt는 ext4, f2fs, UBIFS, CephFS에만, fs-verity는 ext4, f2fs, btrfs에만 있다(커널 문서). 9P, virtio-fs, HCS `Plan9`은 둘 다 없고 casefold와 프로젝트 쿼터도 없다. 그래서 `/data`를 넘길 수 없다.
- 쓰는 만큼 키우는 ext4: 모든 블록 할당이 `ext4_has_free_clusters`를 지나고, 실패한 할당은 모두 `ext4_should_retry_alloc`에서 다시 시도하며, 그 호출자는 저널 핸들을 닫은 뒤 부른다(예외 둘: `ea_inode`와 쿼터 파일). `ext4_resize_fs`는 inode 잠금과 `sb_start_write`를 잡지 않는다. 그래서 재시도 자리에서 커널이 키우면 요청 크기와 쓰기 속도에 상관없이 보인 공간을 쓸 수 있다. `fallocate`는 I/O 없이 공간을 잡으므로 쓰기 속도로 여유를 정하는 방법은 성립하지 않는다.
- 크기를 보이는 길: 설정의 전체 크기는 512 GB 이하면 `statfs`, 넘으면 vold가 읽는 userdata 블록 장치의 크기다. 남은 공간, 할당 판단, 저장 공간 부족 처리는 모두 `f_bavail`이다.
- 구현(2026-12-10): 커널 패치는 `dsa/kernel/patches/ext4-host-space.patch`(보이는 값과 할당 상한)와 `ext4-on-demand-grow.patch`(키움)다. 패치는 이름 순서로 겹쳐 적용되므로 키움 패치가 상한 패치 뒤에 오도록 설계의 `ext4-grow-on-demand`를 `ext4-on-demand-grow`로 이름 지었다. 확장 중에는 상류 `ext4_update_super`가 예약 블록을 비율로 늘리지 않게 막아 128 MiB를 지킨다.
- 결정: 대안 C(INTENT_legacy D31). 잴 것: 걸음 하나의 확장 시간과 쓰기 대기, 새 설치와 옮긴 디스크의 slab과 버퍼, 첫 부팅 시간, 예약 파일 지우기 시간, 체크포인트 중의 확장, `df`와 설정 화면과 호스트 남은 공간의 차이.

## R79. 자주 쓰는 앱을 `speed`로 컴파일하면 메모리가 주는가 (NFR-1)

- 확인한 판: DSA 1.1.1-dev.90, Android 17(16373615), Windows 11 Pro 26300, Spotify. 2026-12-11.
- 방법: 회차마다 Android를 다시 켜고 Spotify를 열어 화면을 12번 넘긴 뒤 `dsa memory`를 기록했다. 닫고 약 5분 뒤에 한 번 더 기록했다. `speed`와 `speed-profile`은 `cmd package compile -f`로 만들고, 매번 `cmd package art dump`와 결과 파일의 크기로 실제로 쓰인 방식을 확인했다.

| | `speed` | `speed-profile` |
|---|---|---|
| 켜 둔 동안 DSA 전체 | 1,579 / 1,527 MiB | 1,138 / 1,245 MiB |
| 그중 VM | 1,350 / 1,335 MiB | 968 / 1,031 MiB |
| 닫은 뒤 DSA 전체 | 333 / 323 MiB | 411 / 252 MiB |
| 첫 프레임까지 | 5.6 / 3.2 / 5.7초 | 2.6 / 2.3초 |
| 컴파일 결과(`base.odex`) | 320 MB | 40 MB |

- 결과: 켜 둔 동안 `speed`가 약 280~440 MiB 더 쓰고 더 늦게 열렸다. `speed-profile`의 첫 회차는 화면의 뷰가 174개로 다른 회차(427~523개)보다 적으므로, 280 MiB 쪽이 더 믿을 만하다. 닫은 뒤의 차이는 흩어짐보다 작다. `speed-profile`에는 앱 이미지(`base.art`)가 있고 `speed`에는 없다.
- 무효로 한 회차: 처음 시도는 `dsa stop`이 저장을 기다리지 않아 다음 부팅에서 `speed`로 되돌아가 있었다(FR-2). 이 회차의 값은 실제로 쓰인 방식인 `speed`로 셌다.
- 한계: 앱 하나, 방식마다 두 번에서 세 번, 5분씩 쟀다. 몇 시간 켜 둔 앱과 스크롤의 부드러움은 재지 않았다.
- 결정: `speed` 컴파일을 없애고 Android의 원래 방식(`speed-profile`)으로 되돌린다(2026-12-11 소유자 결정). 넣은 커밋은 `189b666b0`(#783)이고, 넣을 때는 효과를 재지 않았다.

R80부터 R102까지는 2026-12-13 소유자와 합의한 설계 문서 "DSA/DSX 새 구조: 커널 exe와 앱별 격리 칸"(Dec 13, 2026 · @Chaeun Mun)를 줄이지 않고 절마다 옮긴 것이다.

## R80. 목표와 조건

VM을 없애고, 진짜 Linux 커널을 Windows 프로그램(`dsa-kernel.exe`)으로 돌리며, Android 프로세스는 각각 Windows 프로세스로 만든다. 세 조건을 동시에 만족하는 것이 목표다.

1. **호환성:** x86과 arm64 번역 문제를 빼고 100%에 가깝게. 커널, bionic, ART, 프레임워크, 시스템 서비스는 진짜를 쓴다.
2. **메모리:** 앱이 없을 때 Windows에서 실제 RAM 100 MiB 미만. 앱이 있을 때는 Android에서 그 앱이 실제로 쓰는 만큼만. 호스트와 겹치는 자원(파일 캐시, 압축, 고정 메모리)은 쓰지 않는다.
3. **샌드박스:** SELinux, 앱별 uid, seccomp를 그대로 유지하고, Windows와의 경계를 더한다.

조건: Android는 멈추지 않는다(쉬는 상태는 Doze). 스냅숏은 쓰지 않는다. 이 구조는 INTENT_legacy D1(전용 VM)을 바꾸며, DSX 저장소를 따로 만드는 일과 함께 결정한다.

## R81. 지금 구조(VM)의 측정값

FLO 하나를 띄우면 FLO 자체는 162 MiB인데 DSA 전체는 1,220 MiB가 된다. 늘어난 몫 대부분은 VM이라서 생기는 커널과 파일 캐시다. 측정: 1.1.1-dev.91, 2026-12-13, 소유자 PC. 띄우기 전 값은 부팅 4분 뒤라 안정되기 전이었다.

| 항목 | FLO 전 (MiB) | FLO 후 (MiB) |
| --- | --- | --- |
| DSA 전체 (호스트 private working set) | 422 | 1,220 |
| VM 실제 RAM | 229 | 1,072 |
| 렌더러 + 창 관리자 + 서비스 + 앱 창 | 130 | 85 |
| Android 안: 파일 캐시 | 498 | 540 |
| Android 안: 커널(slab, 페이지 표, zram 저장소 등) | 453 | 340 |
| Android 안: 프로세스 anon | 53 | 244 |
| Android 안: 부팅 예약 | 62 | 62 |
| FLO (PSS) |  | 162 |

- 쉬는 동안 Windows가 거둬 간 메모리가 앱 하나를 여는 순간 거의 통째로 다시 올라온다.
- 앱이 없어도 백그라운드 앱(Spotify 366 MiB)과 Play 서비스 프로세스 6개가 남아 있었다.
- 호스트 프로세스만으로 80~130 MiB라, 앱이 없을 때 100 MiB 미만은 VM 구조에서는 닿을 수 없다.

## R82. 다른 프로젝트가 진짜로 쓰는 층

흉내 내는 층이 많을수록 호환성이 떨어지고, 커널을 VM에 두면 메모리가 겹친다. 이 구조는 커널을 진짜로 두되 VM에 넣지 않는 다섯 번째 자리다.

|  | 커널 | bionic | 런타임 | 프레임워크 | 시스템 서비스 | 샌드박스 |
| --- | --- | --- | --- | --- | --- | --- |
| [Mac.apk](https://github.com/kksimp/Mac.apk) | 없음 | 흉내 | OpenJDK (ART 아님) | 흉내 | 흉내 | 없음 |
| droidsim (Google Android CLI의 `android apksim`) | 없음 | 확인 못 함 | 진짜 ART | 진짜 | 앱 안에서 흉내 | 확인 못 함 |
| [apksim](https://apksim.dev/latest/) (`aglose/apksim`, R145) | 없음 | macOS 호출로 바꿈 | JVM(HotSpot, ART 아님) | 진짜(Robolectric) | 앱 안에서 흉내 | `sandbox-exec`(보안 경계 아님) |
| [Anside](https://github.com/Simpleyyt/Anside) | 커널 호출만 흉내 | 진짜(조금 고침) | 진짜 | 진짜 | 진짜 | 없음 |
| Waydroid | 진짜(호스트와 공유) | 진짜 | 진짜 | 진짜 | 진짜 | 컨테이너 |
| 지금 DSA | 진짜(VM 안) | 진짜 | 진짜 | 진짜 | 진짜 | SELinux + VM |
| **새 구조** | **진짜(exe)** | 진짜 | 진짜 | 진짜 | 진짜 | SELinux + 격리 칸 + AppContainer |

- Mac.apk: 79개 앱 중 57개 완전 동작. 실패는 대부분 다시 만든 프레임워크와 서비스에서 났다.
- Anside: Douyin을 켰을 때 전체 4.6 GB로 에뮬레이터(4.5 GB)와 비슷했다. CPU는 0.85코어 대 7코어.
- droidsim은 공식 문서가 없고, 개발자의 글과 GitHub 이슈만이 근거다. 앱 하나만 돌리는 개발 도구다.

## R83. 구조 개요

네 제품의 층을 같은 표 모양으로 적는다. 표에 없는 층은 아직 정하지 않은 것이다. 아래의 커널, fork, 샌드박스, 메모리 절은 DSA의 Windows 호스트를 기준으로 자세히 적는다.

#### 설치와 계정 (DSA, DSX 모두)

- 설치는 운영체제의 시스템 경로(Windows는 `Program Files`)에 한다. 사용자 경로에는 설치하지 않는다.
- 호스트의 모든 사용자가 설치된 한 벌을 함께 쓴다.
- 데이터는 사용자마다 따로 가진다.

### DSA (Android 게스트)

호스트: Windows, macOS, Linux, Android, WASM.

| 층 | 구조 |
| --- | --- |
| 커널 | 진짜 Linux 커널(binder 포함), DSA 전용. Windows와 macOS에서는 커널 프로세스 하나(Windows는 `dsa-kernel.exe`). 커널 소스의 `arch/`만 새로 작성한다. Linux와 Android 호스트에서는 게스트 커널을 두고 대부분을 호스트 커널로 통과시킨다(검사는 게스트 커널, 실행은 호스트). WASM에서는 커널을 wasm으로 빌드한다 |
| 사용자 영역 | bionic, ART, 프레임워크, 시스템 서비스를 진짜 그대로 쓴다. Android 프로세스마다 호스트 프로세스 하나 |
| 시스템 콜 전달 | Windows: 프로세스마다 붙는 WHP 격리 칸. macOS: Hypervisor.framework 격리 칸. `syscall` 명령이 그대로 걸려 커널 프로세스로 가므로 앱 코드를 고치지 않는다. Linux와 Android: 통과 |
| 앱 메모리 | 그 호스트 프로세스의 일반 메모리를 격리 칸에 연결한다. 호스트가 직접 관리한다 |
| 파일 | 커널의 파일 시스템이 호스트 파일 위에서 호스트의 캐시를 쓴다. 캐시는 하나 |
| HAL (소리, 카메라, 위치, 그래픽) | 호스트. 그래픽은 Vulkan API 원격, OpenGL ES는 그 위의 ANGLE. Linux와 Android 호스트는 GPU 장치를 통과시킨다 |
| 창 | 앱마다 호스트 창 하나. 제목 표시줄은 호스트 창의 것으로 바꾼다. 앱 런처는 없다 |
| Play 서비스 | 프로젝트가 싣지 않는다. 사용자 선택 |

격리 칸은 Android도 커널도 품지 않는다. 하는 일은 앱 코드를 고치지 않고 돌리면서 시스템 콜을 빠짐없이 잡는 것뿐이다. x86에서 `syscall` 명령(2바이트)을 점프로 바꿔 쓰기 어려운 문제도 이것으로 피한다.

DSL, DSG, DSW의 구조는 https://github.com/thisisthepy/desktop-subsystem-for-everything 에 있다.

## R84. 커널: UML 방식의 Windows `arch/`

커널 소스에서 `arch/` 하나만 새로 만들고 나머지(VFS, binder, SELinux, 네트워크, 스케줄러, 메모리 관리)는 진짜를 그대로 쓴다. 보통의 x86 커널은 CPU를 직접 쥐어야(최고 권한 모드, 페이지 표, 인터럽트) 돌기 때문에, exe로 돌려면 이 부분을 바꿔야 한다.

| 후보 | 사용자 프로세스와 메모리 | 판단 |
| --- | --- | --- |
| LKL | 다루지 않음. `mmap`, `fork`를 커널 밖에서 따로 만들어야 함 | 맞지 않음. 호환성 위험이 커널 밖에 생김 |
| UML | 커널 자신의 코드가 처리. Linux 호스트 전용 | 방식을 따름 |
| **새 Windows `arch/`** | 커널이 결정하고, `arch/`는 페이지 표 대신 WHP 격리 칸에 메모리를 붙이는 호출로 바꿈 | 채택 |

직접 만드는 부분은 `arch/` 하나로 좁혀지고, 그 위는 모두 진짜다. UML이 이 방식으로 일반 배포판을 통째로 돌린다는 것이 근거다. Windows판은 새로 만들어야 하고, 시험한 적은 없다.

### fork

Win32 API에는 fork가 없지만 NT 커널에는 있다. WSL1의 `lxcore.sys`는 NT 메모리 관리자에게 주소 공간을 copy-on-write로 복제하게 해서 fork를 처리했다. 사용자 모드에서도 `RtlCloneUserProcess`, `NtCreateProcessEx`로 부를 수 있다. (기억에 기대른 내용이며 문서를 다시 확인하지 않았다.)

1. **Windows 프로세스를 COW로 복제:** NT의 복제 기능을 쓰고, 새 프로세스에 격리 칸을 새로 붙인다.
2. **커널이 직접 COW (채택):** 진짜 커널이 COW를 결정하고, `arch/`는 공유 메모리 구역을 두 격리 칸에 읽기 전용으로 붙였다가 쓰기가 일어난 페이지만 나눈다.

zygote는 fork를 자주 하므로, 격리 칸에 메모리를 붙이고 떼는 비용이 충분히 빠른지가 핵심 질문이다.

## R85. 샌드박스

Android의 샌드박스는 진짜 커널이 그대로 하고, Windows와의 경계는 Windows가 더한다. 모든 시스템 콜이 진짜 커널을 지나므로 SELinux가 빠짐없이 검사한다.

| 경계 | 누가 | 무엇을 막나 |
| --- | --- | --- |
| 앱 ↔ 앱, 앱 ↔ 시스템 | SELinux, 앱별 uid, seccomp (진짜 커널) | 지금 Android와 같음 |
| 앱 ↔ Windows | WHP 격리 칸 | 앱 코드는 칸 안에서만 돌고, 붙여 준 메모리만 보며, Windows API를 부를 수 없음 |
| 커널 exe ↔ Windows | AppContainer 같은 낮은 권한 | 커널에 결함이 있어도 그 exe의 권한 밖으로 못 나감 |

VM과 다른 점: 지금은 커널을 뚫어도 VM 안에 갇히지만, 이 구조에서는 커널 exe의 Windows 권한까지 간다. 커널 exe의 권한을 얼마나 좁게 묶느냐가 VM 경계를 대신한다.

## R86. 메모리

모든 페이지가 Windows가 아는 프로세스나 파일 캐시에 속하므로, Windows가 다른 프로그램과 똑같이 관리한다. VM일 때는 Windows가 VM 메모리를 하나의 덩어리로만 봐서 무엇이 쉬는 메모리인지 몰랐다.

| VM에서 드는 몫 | 새 구조 |
| --- | --- |
| 고정 VM 메모리, 추가 메모리용 장부(48), 부팅 예약(62) | 없음 |
| zram 저장소(94~184) | 없음. 압축은 Windows가 함 |
| 파일 캐시(498~540) | Windows 파일 캐시 하나로 |
| 커널 자료(slab, 페이지 표 등) | 커널 exe의 메모리. 쓰지 않는 부분은 Windows가 줄임 |
| 쉬는 프로세스 | Windows가 쉬는 프로그램처럼 줄임. 작업 관리자에 앱별로 보임 |

앱이 없을 때 남는 것은 커널 exe의 자료와 시스템 서비스 중 지금 깨어 있는 부분뿐이다. 동시에 따로 해야 할 일: 창이 없으면 렌더러와 창 관리자를 끝내고, 창 없는 앱 프로세스(Spotify 같은)를 정리하며, Play 서비스는 필요할 때만 뜨게 한다. 이 수치는 아직 재 본 적이 없다.

## R87. 위험과 첫 시험

가장 큰 위험은 Windows `arch/`의 메모리 관리가 진짜 커널의 기대를 정확히, 빠르게 따르느냐다. 여기서 막히면 구조 전체가 막히므로 이것부터 시험한다.

1. zygote의 fork: 격리 칸에 메모리를 붙이고 떼는 비용과 COW 정확성
2. binder의 메모리 매핑
3. 시그널, `futex`, `ptrace`
4. 커널 파일 시스템이 Windows 캐시를 쓸 때 `/data`의 쓰기와 일관성
5. 앱이 없을 때와 FLO를 띄웠을 때의 실제 RAM

열린 질문

- x86 PC에서 arm64 앱의 네이티브 코드 번역은 이 구조에서도 따로 필요하다. 2026-12-16에 소유자가 지금 쓰는 번역기를 그대로 쓰기로 정했다(SPEC FR-25).
- DSX 저장소와 나눌 경계: 커널 exe와 격리 칸은 Linux 게스트에도 그대로 쓰일 수 있다.

## R88. 검토한 다른 방식

2026-12-06부터 12-13까지 논의한 방식과 그 결론이다. 새 구조의 근거가 된 것은 unkernel(진짜 커널에 `arch/`만 새로)과 UML(커널이 사용자 프로세스를 직접 관리)이다.

| 방식 | 무엇인가 | 결론 |
| --- | --- | --- |
| [unkernel](https://github.com/pithings/unkernel) | 진짜 Linux v7.3에 `arch/wasm`을 새로 만들어 WebAssembly 모듈 하나로 빌드. fork, mmap, CoW, 시그널은 진짜 mm 코드. 사용자 공간은 aarch64 에뮬레이터 kwemu(초당 2.5~3억 명령). 커널이 `/init`까지 약 70 ms. GPL-2.0 | `arch/`만 바꾸면 진짜 커널이라는 선례. 사용자 공간을 에뮬레이터로 돌리는 부분은 느려서 받지 않음. WASM 호스트 후보로는 R76에 기록 |
| UML (User Mode Linux) | 진짜 커널을 일반 프로세스로. 사용자 프로세스와 메모리를 커널 자신의 코드로 관리. Linux 호스트 전용 | **채택한 방식의 모델.** Windows판 `arch/`를 새로 만듦 |
| LKL (Linux Kernel Library) | 진짜 커널을 라이브러리로. `arch/lkl` | 사용자 프로세스를 다루지 않고, 사실상 CPU 하나로 돔. 채택 안 함 |
| gVisor KVM 플랫폼 | 앱을 가상 CPU의 ring 3에 두고, 시스템 콜이 나면 VM exit로 호스트의 Sentry에 넘김 | Sentry는 Go로 다시 만든 커널이라 호환 레이어. **앱 가두는 틀만 참고** |
| [LiteBox](https://github.com/microsoft/litebox) | Microsoft, MIT, Rust. VM도 커널도 없이 Linux 프로그램을 Windows 프로세스에서. 메모리는 `VirtualAlloc2`로 그 프로세스 것 | 호환 레이어라 제외(소유자 지적). fork와 binder 없음. **앱 메모리를 Windows 프로세스 것으로 두는 방식만 참고** |
| Twoyi | Android 호스트에서 커널 인터페이스를 흉내 내고 그 위 Android는 진짜. 부팅 약 1초 | Windows로 옮기면 WSL1의 길. R75에 기록 |
| [xnulinux](https://github.com/AFK-surf/xnulinux) | macOS 커널(XNU)을 Linux 커널 모듈로 올림 | 진짜 커널을 다른 OS 위에 얹은 예. 8 GB 예약, 격리 없음. Windows에서는 커널 보호에 막힐 것으로 봄(확인 전) |
| Waydroid (Linux 호스트 커널 공유) | LXC 컨테이너로 Android `/init` 실행 | user namespace 분리 없음, Android SELinux 안 돎, 호스트 커널 공유. Linux 호스트가 VM을 택한 이유 |
| WHP로 VM을 직접 만들기 (12-11 제안) | 커널 전체를 VM 안에 두고 메모리만 쓸 때 받기 | 게스트 커널 몫(약 250 MiB)이 그대로라 앱이 없을 때 100 MiB 미만 목표에 못 미침 |
| 시스템 이미지 DAX (R39) | `system.vhdx`를 VirtualPMem으로 붙여 호스트 파일 캐시를 같이 씀 | 구현돼 있으나 기본 꺼짐(`direct_mapped_images`), PC에서 재지 않음. dm-verity와 함께 못 씀, 페이지 구조 37.8 MiB(R61), PROJECT Q12 |
| 부팅 뒤 스냅숏 | 부팅된 상태를 저장했다 되살림 | 소유자 거부. 항상 켜져 있는 Android가 목표(D33, D7) |
| Android 멈추기 (12-13 제안) | 앱이 없을 때 vCPU를 세우고 메모리를 Windows에 넘김 | 소유자 거부. Android는 멈추지 않음 |
| Wine | Windows 앱을 Linux에서 | DSX의 경쟁 상대. 게스트가 아님 |
| simbox / x86sim | iOS 시뮬레이터를 Linux에서 VM 없이(Darling + dynarmic + metal2vulkan). Mac VM은 QMP로 vCPU만 세워 316 ms에 재개 | 샌드박스 없음. 가져올 것 없음 |

## R89. ART의 자리와 VM을 어디까지 없애는가

ART는 각 Android 프로세스 안, 즉 그 프로세스의 격리 칸 안에 지금 Android와 같은 자리로 남는다. x86_64 Android 빌드의 ART를 그대로 쓰며 고치지 않는다. `dsa-kernel.exe`에는 ART가 없다.

- **ART를 커널처럼 밖으로 빼지 않는 이유:** 커널과 앱 사이에는 시스템 콜이라는 좁은 문이 이미 있지만, ART는 앱의 코드를 실행하는 엔진이라 떼어 낼 경계가 없다. 메서드 호출과 객체 접근(초당 수억 번)이 프로세스 경계를 넘게 되고, 가비지 컬렉터는 앱의 힙을 직접 훑어야 한다. ART 하나를 모든 앱이 같이 쓰면 앱이 한 프로세스에 모여 샌드박스가 깨진다.
- **나눠 쓸 부분은 이미 나눠 쓴다:** `libart.so`, boot image, 미리 컴파일한 프레임워크 코드는 zygote 덕분에 하나만 올라간다. 새 구조에서는 이것이 Windows 공유 구역(section)으로 여러 격리 칸에 같이 붙는다. 앱마다 남는 힙과 JIT 코드는 그 앱 자신의 몫이다.

|  | 지금 DSA | 새 구조 |
| --- | --- | --- |
| Android가 도는 VM (HCS, `vmmemDSA`) | 있음 | 없음 |
| 고정 메모리, 가상 디스크, 가상 네트워크 | 있음 | 없음 |
| 게스트 부팅 | 있음 | 없음. Android의 시작 과정만 남음 |
| CPU 가상화 기능 (WHP) | VM을 돌림 | 프로세스마다 격리 칸으로만 |

Windows의 가상 머신 플랫폼 기능은 지금처럼 켜야 한다. DSX의 Windows 게스트는 NT 커널을 바꿀 수 없어 VM이 남는다.

## R90. Android 서비스를 Windows가 다루는 방식

Android 서비스(`system_server`, `surfaceflinger`, Play 서비스 등)는 각각 Windows 프로세스라, 메모리와 CPU 면에서는 Windows의 일반 프로세스처럼 다뤄진다. 켜고 끄는 관리는 Android의 `init`이 계속 맡는다.

|  | 누가 | 내용 |
| --- | --- | --- |
| 보이는 모습 | Windows | 작업 관리자에 서비스와 앱마다 메모리, CPU가 보인다 |
| 메모리 | Windows | 쉬는 프로세스를 다른 프로그램처럼 줄이고, 압축하고, 내보낸다 |
| 우선순위 | Android → Windows | Android의 프로세스 상태(화면 앞, 백그라운드, 캐시됨)를 Windows 우선순위, 효율 모드(EcoQoS), 메모리 우선순위로 잇는다 |
| 켜고 끄기 | Android `init` | 순서, 죽었을 때 다시 켜기, SELinux 권한과 uid를 `init`이 정한다 |
| 묶음 | Windows 잡 오브젝트 | Windows 서비스는 `dsa-hostd` 하나. Android 프로세스는 그 아래 잡 오브젝트로 묶여 DSA를 멈추면 한 번에 정리된다 |

각 Android 서비스를 Windows 서비스 관리자(SCM)에 따로 등록하지는 않는다. SCM이 따로 끄고 켜면 Android가 깨지고, Windows 서비스의 높은 권한은 샌드박스와 맞지 않는다.

**필요할 때만 켜기:** Android의 lazy HAL과 lazy binder 서비스는 누가 부를 때만 켜졌다가 쓰는 사람이 없으면 스스로 꺼진다. 이 범위를 늘리는 것이 앱이 없을 때의 메모리를 줄이는 방법 중 하나다. `system_server`처럼 늘 있어야 하는 것은 대상이 아니다.

**백그라운드 서비스:** 쓰지 않는 동안에는 Windows가 메모리를 줄이고 낮은 우선순위로 돌린다. 다만 알람, 잡, 동기화로 깨어날 때마다 그때 건드리는 메모리는 다시 올라오고, 그때의 binder 호출은 시스템 콜 비용을 낸다. Doze가 깨어나는 횟수를 묶어 주므로 이 비용은 줄지만 없어지지는 않는다.

## R91. 예상 호환성과 메모리

둘 다 시험 전 추정이다. 호환성의 목표는 지금 DSA와 같은 수준이고, 메모리는 앱이 없을 때 100 MiB 안팎, FLO 하나에 약 400~600 MiB로 본다.

**호환성:** 커널 위의 모든 것과 커널 코드가 지금과 같다. 달라지는 곳은 Windows `arch/` 하나이고, 위험은 `mmap`, fork, 시그널, `futex`, 스레드와 CPU 시간 처리에 있다. 숫자는 Android 호환성 시험(CTS)을 지금 DSA와 새 구조에서 둘 다 돌려 통과율을 비교해 얻는다.

|  | 지금 DSA (실측, MiB) | 새 구조 (추정, MiB) |
| --- | --- | --- |
| 앱 없음 | 292~422 | 100 안팎 |
| FLO 하나 | 1,220 | 400~600 |

- **앱 없음:** 서비스 약 20, 커널 exe의 자료 수십, 깨어 있는 시스템 서비스의 일부가 남는다. 창이 없을 때 렌더러와 창 관리자를 끄는 일도 함께 해야 한다. 가장 불확실한 값은 쉬는 Android가 실제로 건드리는 메모리 양이다.
- **FLO 하나:** FLO 자체 약 160, 깨어난 시스템 서비스 약 200~300, 커널 exe 약 50, 렌더러와 창 관리자 약 60~90. 파일 캐시 540은 Windows 캐시로 넘어가고, zram 94, 부팅 예약 62, VM 고정 메모리는 빠진다.

세 값은 Windows `arch/`를 만들기 전에 지금 DSA에서 먼저 잴 수 있다. 쉬는 Android가 건드리는 메모리, 초당 시스템 콜 수, CTS 기준 통과율이다.

## R92. AI 에이전트 친화성

AI 에이전트가 Android 앱을 사람처럼 보고 다룰 수 있게 한다. 두 방식을 모두 지원한다. **Computer-use**는 에이전트가 Windows 데스크톱을 다루듯 앱 창을 다루는 방식이고, **Mobile-use**는 에이전트가 휴대폰을 다루듯 Android 앱을 직접 다루는 방식이다. 두 방식 모두 소유자의 마우스와 키보드를 빼앗지 않고, 창이 가려지거나 최소화돼 있어도 동작해야 한다.

### 이미 있는 것 (develop 기준)

- **접근성 트리:** 게스트 에이전트의 `HostAccessibilityService`와 `AccessibilityExport.kt`가 태스크 창의 접근성 노드를 읽어 `AccessibilityTree` 메시지로 보낸다. 노드에는 역할, 텍스트, 범위, 컬렉션, 사용자 정의 동작, 링크가 담긴다. 호스트 클라이언트가 원할 때(`AccessibilityWatch on`)만 읽으므로, 쓰지 않으면 비용이 없다.
- **Windows UIA 연결:** `app_window/accessibility.rs`와 `accessibility_patterns.rs`가 이 트리를 각 앱 창의 UI Automation 트리로 내보낸다. 화면 읽기 프로그램과 검사 도구가 쓴다.
- **입력 명령:** `dsa tap <package> <x> <y>`, `dsa key <package> <key>...`가 있다.
- **없는 것:** 앱 하나의 스크린샷 명령, 끌기·밀기·여러 손가락 터치, 마우스 이동·휠·오른쪽 클릭, 텍스트 입력 명령, 에이전트용 API(MCP)가 없다.

### 화면 구조 (접근성)

| 방식 | 경로 | 에이전트가 쓰는 것 |
| --- | --- | --- |
| Computer-use | Android 트리 → 앱 창의 UIA 트리 | Windows의 UI Automation. 다른 Windows 앱과 똑같이 읽고 `Invoke`, `Value`, `Scroll` 패턴으로 조작 |
| Mobile-use | Android 트리 → DSA API | uiautomator dump와 같은 모양의 노드 트리(JSON). 노드 id, 클래스, 텍스트, `content-desc`, 범위, 동작 목록 |

- 노드 id는 화면이 바뀌어도 같은 노드면 유지돼야 한다. 에이전트가 "이 버튼을 누른다"를 id로 할 수 있다.
- 범위는 앱 창 기준 좌표와 Android 화면 좌표를 둘 다 준다. 두 좌표계 사이의 배율(DPI)도 함께 준다.
- 동작(클릭, 텍스트 넣기, 스크롤, 사용자 정의 동작)은 접근성 동작으로 바로 보낼 수 있다. 좌표 클릭보다 정확하다.
- 그림으로만 그린 텍스트(게임 등)는 트리에 없다. 이때는 스크린샷과 문자 인식(OCR)을 쓴다.

### 앱 하나의 스크린샷

호스트 합성기가 이미 태스크마다 레이어를 따로 받는다. 그래서 **그 태스크의 버퍼만 읽어** 이미지로 만든다.

- 다른 창에 가려졌거나, 최소화됐거나, 다른 모니터에 있어도 그 앱만 찍힌다. 데스크톱 전체를 찍고 자르는 방식이 아니다.
- 크기는 Android 화면 픽셀 그대로, 또는 창 크기로 맞춘 것을 고를 수 있다. 어느 쪽인지와 배율을 함께 준다.
- `FLAG_SECURE` 창(결제, 비밀번호 화면)은 Android 규칙대로 찍지 않고 검은 화면으로 준다.
- Computer-use 도구는 Windows Graphics Capture로 창을 찍어도 된다. 앱 창이 진짜 Windows 창이기 때문이다.

### 입력 전달

입력은 Windows의 `SendInput`(실제 마우스·키보드)을 거치지 않고, **제어 채널로 그 앱의 태스크에 바로** 보낸다. 그래서 소유자의 커서와 포커스를 건드리지 않고, 창이 앞에 없어도 된다.

| 입력 | Android로 가는 모양 | 비고 |
| --- | --- | --- |
| 터치 | 그 태스크 화면의 `MotionEvent` (손가락 id별 down, move, up) | 탭, 길게 누르기, 끌기, 밀기, 두 손가락 확대를 경로와 시간으로 표현 |
| 마우스 | 마우스 `MotionEvent` (hover, 버튼, 휠) | 오른쪽 클릭, 휠 스크롤, 마우스 오버가 터치와 다르게 가야 하는 앱이 있음 |
| 키 | `KeyEvent` (누름, 뗌, 누르고 있기, 조합키) | 뒤로, 홈, Enter, 방향키, 단축키 |
| 텍스트 | 에이전트의 `InputConnection`에 `commitText` | 한글 등 어떤 글자든 그대로 들어감. 게스트 키보드를 거치지 않음(D6) |

- 좌표는 스크린샷과 같은 좌표계를 쓴다. 에이전트가 본 그림의 좌표를 그대로 누를 수 있다.
- Computer-use 도구가 실제 마우스·키보드로 앱 창을 다뤄도 지금처럼 동작한다. 앱 창은 Windows 창이고 입력은 이미 Android로 전달된다.

### 에이전트가 부르는 곳

- **DSA 로컬 API와 `dsa` 명령:** 태스크 목록, 앱 실행, 트리 읽기, 스크린샷, 탭, 끌기, 키, 텍스트, 접근성 동작. 모두 `--json`으로 결과를 준다.
- **MCP 서버:** 같은 기능을 MCP 도구로 내놓아, AI 에이전트가 바로 쓸 수 있게 한다.
- **기존 Mobile-use 도구와의 호환:** 많은 도구(Appium, uiautomator2 등)가 adb를 쓴다. DSA는 제어를 adb로 하지 않으므로(D3), adb 호환 다리는 선택 사항으로 둔다.

### 안전

- 에이전트 접근은 소유자가 앱별로 허락한다. 허락 없는 앱의 트리와 스크린샷은 주지 않는다.
- 에이전트가 넣은 입력은 표시하고 기록한다. 소유자가 언제든 멈출 수 있어야 한다.
- `FLAG_SECURE` 화면은 찍지 않는다.

### 새 구조와의 관계

위 경로는 모두 게스트 에이전트와 호스트 합성기를 지나므로, 지금 VM 구조와 새 구조에서 똑같이 동작한다. 접근성 트리와 입력의 규칙은 코어에 두고, UIA 연결처럼 OS에 붙는 부분만 플랫폼마다 둔다(macOS는 AX). 이 섹션의 기능은 SPEC FR-45가 요구사항으로 받는다(2026-12-13 뒤 더함).

## R93. 터미널

WSL처럼 DSA(Android)와 DSL(DSX의 Linux 게스트)도 Windows Terminal의 프로필로 등록해, 새 탭에서 바로 게스트 셸을 연다. 터미널은 adb를 거치지 않고 제어 채널을 쓴다(D3).

### Windows Terminal 등록

- WSL은 Terminal에 들어 있는 동적 프로필 생성기로 등록된다. 제3자 프로그램은 **JSON 프래그먼트 확장**으로 등록한다. 설치 프로그램이 모든 사용자용은 `%ProgramData%\Microsoft\Windows Terminal\Fragments\DSA`, 사용자별은 `%LOCALAPPDATA%\Microsoft\Windows Terminal\Fragments\DSA`에 JSON 파일을 둔다. (경로는 기억에 기대른 것이며 문서를 다시 확인해야 한다.)
- 프로필 내용: 이름(상표 규칙에 맞게, 예: "Android (DSA)"), 아이콘, 명령 `dsa shell`, 시작 폴더.
- 설치할 때 넣고 제거할 때 지운다. Android 버전이나 DSL 배포판이 여럿이면 프로필도 여럿이 된다.

### `dsa shell` (DSL은 `dsl shell`)

| 기능 | 방법 |
| --- | --- |
| 대화형 셸 | 게스트에 pty를 열고 제어 채널로 입출력을 잇는다. Android는 `shell` uid로 열고, root는 `su`의 소유자 승인을 거친다 |
| 창 크기 | Terminal 창이 바뀌는 이벤트를 받아 게스트 pty에 전달(`TIOCSWINSZ`) |
| Ctrl+C 등 | 제어 문자를 그대로 보내 게스트의 시그널이 되게 함 |
| 명령 하나 실행 | `dsa shell -- <명령>`. 표준 입출력과 종료 코드를 그대로 돌려 Windows 파이프라인에서 쓸 수 있음 |
| 파일 경로 | Windows 경로와 게스트 경로를 바꾸는 규칙(WSL의 `wslpath`에 해당) |
| 없을 때 시작 | 게스트가 쉬고 있으면 깨우고 연다 |

### 새 구조에서

셸은 Android(또는 Linux) 프로세스 하나이므로 새 구조에서는 격리 칸에서 도는 Windows 프로세스가 된다. pty는 커널 exe가 만들고, `dsa shell`은 그 pty에 붙는다. 터미널 규칙과 프로필 내용은 코어에 두고, Windows Terminal 프래그먼트와 macOS의 터미널 프로필처럼 OS에 붙는 부분만 플랫폼에 둔다. 이 기능은 SPEC FR-46이 요구사항으로 받는다(2026-12-13 뒤 더함).

## R94. 배포 서명

서명은 배포 직전에 붙이는 단계가 아니라, **코드를 쓰는 단계부터 설계 조건으로** 다룬다. 새 구조는 프로세스와 실행 파일이 많아지고, 서명하지 않은 파일은 Windows의 Smart App Control, SmartScreen, Defender, 기업의 WDAC가 막거나 경고한다. 나중에 서명을 더하면 구조를 다시 고쳐야 하는 경우가 생긴다.

### 코드를 쓸 때 지킬 규칙

1. **실행되는 모든 Windows 파일은 서명할 수 있어야 한다.** `dsa-kernel.exe`, 격리 칸을 띄우는 프로세스, `dsa.exe`, 서비스, 렌더러, 설치 프로그램, DLL까지. 실행 중에 exe나 DLL을 만들어 디스크에 쓰고 실행하는 설계는 하지 않는다.
2. **서명된 파일을 설치 후에 고치지 않는다.** 설정이나 데이터는 따로 둔다. 실행 파일에 값을 써 넣으면 서명이 깨진다.
3. **로드하는 코드는 서명을 확인한다.** 플러그인, 번역 라이브러리, 업데이트로 받은 파일은 서명과 게시자를 확인한 뒤에만 씁다.
4. **번역기와 JIT:** 메모리 안에서만 만드는 코드는 괜찮다. 다만 격리 칸 밖의 Windows 프로세스에서 만드는 것은 정책(ACG 등)에 막힐 수 있으므로, 가능하면 격리 칸 안에 둔다.
5. **권한과 서명을 함께 설계한다.** AppContainer로 도는 커널 exe, 서비스의 허용 목록, 방화벽 규칙은 서명된 경로와 게시자에 묶는다.
6. **키는 저장소에 두지 않는다.** CI 비밀값이나 서명 서비스에 두고, 개발 빌드는 테스트 키로 서명해 서명 경로가 늘 실행되게 한다.
7. **서명된 결과로 시험한다.** CI 시험은 서명한 파일을 Smart App Control과 같은 정책이 켜진 환경에서 돌려, 서명 때문에 막히는 것을 미리 찾는다.

### 서명할 대상

| 대상 | 서명 |
| --- | --- |
| Windows 실행 파일, DLL, 설치 프로그램 | Authenticode (타임스탬프 포함) |
| Windows Terminal 프래그먼트, 설정 파일 | 설치 프로그램의 서명으로 함께 보호 |
| Android 이미지 | 플랫폼 키, verified boot(AVB), 이미지 목록의 서명(`image.json.sig`, 지금도 있음) |
| DSA 에이전트 등 시스템 앱 | 플랫폼 키로 APK 서명 |
| 커널 exe | Authenticode. GPL 코드여도 서명에는 문제가 없고, 소스 공개 의무를 따로 지킨다 |
| macOS | Developer ID 서명, 공증(notarization), 하이퍼바이저 entitlement |
| Linux 패키지 | 패키지 저장소의 GPG 서명 |

코드 서명 요구사항 FR-37(옛 FR-39)은 아직 Draft이고, 어떤 인증서를 쓸지는 소유자가 정한다. 이 섹션은 그 결정과 상관없이 코드가 서명 가능한 모양을 지키게 하는 규칙이다.

## R95. 다른 실행 대상

Windows 외에 두 실행 대상을 지원한다.

- **wasm (브라우저):** 커널을 wasm으로 빌드해(unkernel의 `arch/wasm`과 같은 방식) 브라우저 안에서 Android를 띄운다.
- **Android 안의 Android:** Android 기기에서 또 하나의 Android를 띄운다. AI 에이전트가 사용자 화면을 방해하지 않고 앱을 띄워 쓰는 데 쓴다. 에이전트는 AI 에이전트 친화성 섹션의 접근성 트리, 스크린샷, 입력 경로를 쓴다.

호스트별 방식은 다음과 같다.

- **Windows:** 커널 프로세스 + WHP로 만든 프로세스별 격리 칸.
- **macOS:** Windows와 같은 구조. 커널 프로세스 + Hypervisor.framework로 만든 프로세스별 격리 칸. 칸 안에는 커널이 없고 앱 코드만 돈다.
- **Linux, Android:** 게스트 커널을 두고 대부분을 호스트 커널로 통과시킨다(아래 통과 섹션).
- **WASM:** 커널을 wasm으로 빌드한다.

## R96. DSA와 DSX, 게스트별 호스트

### DSA와 DSX의 차이

|  | DSA | DSX |
| --- | --- | --- |
| 앱 런처 | 없다. 앱은 호스트의 시작 메뉴와 작업 표시줄에서 연다 | 원하면 게스트의 바탕화면을 띄운다 |
| 화면 | 앱마다 호스트 창 하나 | 앱 창으로도, 각 운영체제의 두 번째 화면(모니터처럼)으로도 동작한다 |
| 제목 표시줄 | 호스트 창의 제목 표시줄로 바꾼다 | 게스트의 창 모양(제목 표시줄, 창 단추)을 그대로 둔다. 대신 호스트의 창 기능을 모두 옮겨 붙인다. 예: Windows에서 최대화 단추에 마우스를 올리면 나오는 스냅 레이아웃, 창 메뉴, 가장자리 스냅, 작업 표시줄 미리 보기 |

**iOS 앱 (DSG):** iOS 앱은 macOS 사용자 영역을 통해 실행되지만, 시뮬레이터 화면을 띄우지 않고 x86sim처럼 앱이 바로 돈다. 앱의 제목 표시줄은 DSA가 호스트 창에 통합하듯 macOS 창 디자인에 통합한다. 호스트마다 다르게 하지 않고, 모든 호스트에서 macOS 창 디자인을 쓴다.

### 게스트별로 지원하는 호스트

| 게스트 | 이름 | 호스트 |
| --- | --- | --- |
| Android | DSA | Windows, macOS, Linux, Android, WASM |
| Windows | DSW (풀네임 없음, 내부 이름 Windmill) | Windows, macOS, Linux |
| Linux | DSL | Windows, macOS, Linux, Android |
| XNU (Darwin 커널 기반) | DSG (풀네임 없음, 내부 이름 Galápagos) | Windows, macOS, Linux |

DSW와 DSG는 약칭만 쓰고 풀네임을 두지 않는다. "Windows"는 Microsoft 상표라 제품 이름에 넣을 수 없고, "Darwin"은 소프트웨어 분야에 다른 회사의 등록 상표가 많기 때문이다. 설명 문장에서는 "runs apps built for Microsoft Windows"처럼 호환을 밝히고 상표 각주를 단다. 로고는 제품마다 따로 만든다.

**우선순위:** DSX의 게스트 가운데 DSG가 가장 나중이다.

**내부 이름의 뜻:**

- **Windmill (DSW):** 영어로 풍차. Wind로 시작해 읽으면 Windows가 떠오르지만, 원래 있는 영어 단어라 Microsoft 상표를 비튼 이름이 아니다. 풍차의 날개는 창틀처럼 생겼고 돌아간다. 창(Windows)이 돌아간다, 곧 Windows 앱이 다른 운영체제 위에서 돌아간다는 그림이다.
- **Galápagos (DSG):** macOS의 커널 쪽 이름 Darwin은 찰스 다윈에서 왔다. Galápagos는 다윈이 진화를 관찰한 섬들이다. Apple이 쓴 이름을 가져오지 않고 Darwin에서 이어지게 골랐다. 따로 떨어진 섬처럼, 앱이 격리된 칸에서 돈다는 구조와도 뜻이 맞는다.

**같은 OS 호스트용 이름:** 게스트와 호스트가 같은 OS일 때의 제품은 "샌드박스"를 붙여 부른다.

| 게스트 = 호스트 | 이름 |
| --- | --- |
| Android 위 Android | DSA 샌드박스 |
| Linux 위 Linux | DSL 샌드박스 |
| macOS 위 macOS (XNU) | DSG 샌드박스 |
| Windows 위 Windows | DSW 샌드박스 |

**샌드박스 앱의 이름:** 샌드박스(DSA, DSL, DSG, DSW 샌드박스)에서 도는 앱은 호스트에 등록될 때 앱 이름 뒤에 `  (Sandbox) `를 붙인다. 예: `Notepad (Sandbox)`. 시작 메뉴, 작업 표시줄, 창 제목, 작업 관리자, 앱 목록 등 이름이 보이는 모든 곳에 같다. 호스트에 같은 앱이 설치되어 있어도 사용자가 둘을 구별할 수 있게 하기 위해서다.

iOS 앱은 XNU 게스트를 통해 간접적으로 지원한다.

## R97. Linux 커널 호스트의 통과(passthrough)

호스트 커널이 Linux인 경우(Linux 호스트, Android 호스트)에는 게스트 커널을 두되, 게스트 커널의 판단이 필요 없는 시스템 콜은 호스트 커널로 바로 보낸다. 호스트 커널만 쓰는 방식은 쓰지 않는다.

- **게스트 커널이 처리:** binder, 파일 열기와 만들기(SELinux 검사), 프로세스 생성, uid와 권한, 동작을 바꾸는 설정.
- **호스트 커널로 통과:** 게스트 커널이 이미 허용한 것을 쓰는 호출. 연 파일과 소켓의 읽기·쓰기, `futex`, 시간, 메모리 할당의 일부.
- **규칙:** 검사는 게스트 커널, 실행은 호스트 커널. 두 커널이 같은 사실(fd 표, 메모리 지도, pid)을 따로 들고 어긋나지 않게, 각 사실의 주인을 하나로 정한다. Android의 SELinux 검사를 건너뛰는 통과는 두지 않는다.
- **적용 대상:** Linux 위 Android, Android 안 Android. 통과되는 호출의 목록은 측정으로 정한다.

### 장치와 자원의 통과

시스템 콜과 같은 원칙(검사는 Android 커널, 실행은 호스트)을 장치와 자원에도 적용한다.

| 항목 | Linux 위 Android | Android 안 Android |
| --- | --- | --- |
| GPU | 호스트의 `/dev/dri` 렌더 노드를 직접 쓴다. Vulkan 원격 전달을 거치지 않는다 | 호스트 기기의 GPU 드라이버를 직접 쓴다 |
| 화면 합성 | Wayland 표면에 dmabuf로 복사 없이 넘긴다 | `HardwareBuffer`와 `SurfaceControl`로 호스트 합성기에 복사 없이 넘긴다 |
| 파일 | 열 때 Android 커널이 SELinux로 검사하고, 읽기·쓰기는 호스트 파일 시스템에서 한다. 페이지 캐시는 하나다 | 같다 |
| 네트워크 | 가상 NIC 없이 호스트 소켓을 쓴다 | 같다 |
| 오디오, 카메라, 센서 | PipeWire, V4L2, IIO로 보낸다 | 호스트 Android의 서비스로 보낸다 |
| 메모리 회수 | 호스트의 cgroup과 메모리 압박 신호를 따른다. zram을 따로 두지 않는다 | 호스트의 lmkd가 안쪽 프로세스까지 본다 |
| ART 파일 | 해당 없음 | 호스트와 Android 버전이 같으면 boot image를 함께 쓴다 |

두 경우 모두 자주 쓰는 경로(GPU, 파일 읽기·쓰기, 네트워크)를 통과 쪽에 둔다. Android 안 Android에서 가로채는 호출은 비용이 크기 때문이다.

### Waydroid와 비교 (Linux 위 Android)

Waydroid 소스, 문서, 이슈에서 확인한 것이다(2026-12-13). "추론"은 설정에서 얻은 결론이다.

| 항목 | Waydroid | DSA 새 구조 |
| --- | --- | --- |
| 메모리 | 예약이나 상한 없음(LXC 설정) | 같음. 게스트 커널만큼 더 듦 |
| 커널 | 호스트 커널에 binder와 PSI가 필요(`drivers.py`, 문서). Fedora 43, Raspberry Pi 5, WSL2에서 시작 실패 보고 | Android 커널을 가져감. 호스트에 binder가 필요 없음 |
| SELinux | 컨테이너 안에서 꺼짐(이슈 #2433, #1179) | Android 정책 그대로 |
| 격리 | uid 매핑 없이 `sys_admin`, `sys_ptrace` 등을 유지, AppArmor 기본 `unconfined`(`config_3`). 특권 컨테이너(추론) | 게스트 커널이 검사. 격리 칸 또는 seccomp |
| 쉴 때 | 앱이 없으면 컨테이너를 얼림(`persist.waydroid.suspend`, 기본 켜짐) | 멈추지 않음. 알람, 푸시, 동기화 유지 |
| GPU | 호스트 `/dev/dri` + Mesa. NVIDIA는 제외되어 SwiftShader(`gpu.py`) | 호스트 `/dev/dri`, NVIDIA 포함 |
| 화면 | Wayland 필수, 앱별 창은 속성으로 켬 | X11과 Wayland, 앱별 창이 기본 |
| Android | 문서상 기본 13, 1.6.3부터 16 이미지 초기 지원 | 지원하는 최신 버전 |
| ARM 번역, Play | 제3자 스크립트 | DSA가 직접 지원 |
| 에이전트, 터미널 | 없음 | 접근성, 스크린샷, 입력 경로, `dsa shell` |

출처: github.com/waydroid/waydroid(`data/configs/config_*`, `tools/helpers/lxc.py`, `drivers.py`, `gpu.py`, `tools/actions/*`), docs.waydro.id, 이슈 #1179, #1394, #2047, #2284, #2433.

## R98. 트레이에서 전체 종료와 시작

DSA는 알림 영역(Windows의 시스템 트레이, macOS의 메뉴 막대, Linux의 패널)에 자기 아이콘 하나를 두고, 메뉴에 [전체 종료]와 [시작]을 둔다.

- [전체 종료]: 앱 창을 모두 닫고 Android를 깨끗하게 끈 뒤, DSA가 띄운 프로세스를 모두 끝낸다. 새 구조에서는 Android 프로세스(격리 칸), 커널 프로세스, 창 관리자, 렌더러가 모두 끝난다. 남는 것은 아이콘을 가진 프로세스와 호스트 서비스뿐이다.
- [시작]: 그 스택을 다시 띄운다.
- 앱 창이 열려 있으면 [전체 종료] 전에 묻는다. 지금 상태에서 할 수 없는 항목은 비활성화한다.

지금 구조의 SPEC에는 FR-2에 같은 내용을 더했다.

## R99. 쉴 때 Android 서비스의 메모리 줄이기

새 구조에서는 건드리지 않는 페이지를 호스트가 내보낸다. 그래서 앱이 없을 때 남는 메모리는 쉬는 Android 서비스가 **실제로 건드리는 양**이고, 이것을 최대한 줄인다.

- **실측 (2026-12-13, 지금 VM 구조, 1.1.1-dev.91):** 앱 창 없이 10분 동안 `system_server`가 89 MiB, `android.ext.services` 28, `networkstack` 19, Play 서비스 17, DSA 에이전트 11 MiB를 건드렸다(smaps `Referenced`, 공유 페이지 중복 포함). 시스템 콜은 초당 113번, binder 트랜잭션은 초당 약 61번이었다.
- **방법:**
  1. 무엇이 서비스를 깨우는지(알람, 잡, 브로드캐스트, 네트워크 확인) 찾아 깨우는 횟수를 줄인다.
  2. 깨어날 때 건드리는 범위를 줄인다.
  3. 늘 떠 있을 필요가 없는 서비스는 lazy HAL과 lazy binder 서비스로 바꿔, 부를 때만 켜지고 쓸 사람이 없으면 꺼지게 한다.
  4. Android를 멈추지는 않는다. 알람, 푸시, 동기화는 계속 돈다.
- **보고 규칙:** 메모리는 항상 private과 공유(PSS)를 함께, 익명과 파일을 나눠 보고한다.

## R100. 쉴 때 메모리 실측과 호스트별 예상 (DSA)

**실측 (2026-12-13, 이 PC, 1.1.1-dev.91, 지금 VM 구조):** 앱 창 없이 2분 뒤, 10분 동안 건드린 양. smaps를 영역마다 나눠 재고, 건드린 양은 영역 안 비율로 나눈 근사값이다. 측정 전에 쓰지 않는 메모리 약 375 MiB가 zram에 밀려나 있었다.

| Android 프로세스 전체 | 상주 | 10분 동안 건드림 |
| --- | --- | --- |
| PSS (공유를 한 번만) | 84 MiB | 58 MiB |
| private | 59 MiB | 46 MiB |
| 익명 | 41 MiB | 32 MiB |

많이 건드린 것(건드린 PSS / private): `system_server` 20.5 / 16.9, `networkstack` 13.3 / 9.9, Play 서비스 6.5 / 4.5, `adbd`(개발자 모드) 4.3 / 4.3, DSA 에이전트 1.9 / 1.8 MiB. 측정 도구가 약 3 MiB를 차지한다.

**호스트별 예상 (앱 없음):** 쉴 때 건드리는 Android 프로세스 약 45~50 MiB(PSS)에 커널을 더한 값이다. 커널 값은 추정이다.

| 호스트 | 커널 | 합계 |
| --- | --- | --- |
| Windows, macOS | 커널 프로세스 30~60 MiB | 약 75~110 MiB |
| Linux, Android | 통과로 줄어 20~40 MiB | 약 65~90 MiB |
| WASM | wasm 메모리는 줄일 수 없어 한 번 커진 만큼 남는다 | 따로 설계한다 |

남은 측정: 커널 프로세스의 실제 크기(지금 VM 커널은 회수 불가 slab 77, 페이지 표 28, vmalloc 41 MiB), 호스트가 건드리지 않은 페이지를 내보내는 속도, 앱이 떠 있을 때의 값.

## R101. 시스템 콜 비용

이 구조에서는 앱의 시스템 콜 하나가 격리 칸을 나갔다 오는 일(VM exit) 한 번이 된다. 2026-12-06에 이 비용이 성패를 가른다고 봤고, 아직 재지 않았다. 아래 수치는 모두 추정이다.

- **지금 VM 구조:** 커널이 VM 안에 있어 시스템 콜은 폰처럼 약 0.1µs. VM exit는 장치 입출력에서만 생긴다.
- **새 구조:** WHP의 exit 왕복은 수 µs로 본다. 시스템 콜마다 수십 배가 든다.
- **binder:** 호출 한 번에 시스템 콜 2~4번과 스레드 전환 두 번이 든다. futex와 epoll이 따라붙는다. 화면이 움직이는 동안 binder 호출은 초당 수천~수만 번이다.
- **결과:** 초당 시스템 콜 10만 번에 각 5µs가 더 들면 전환에만 CPU 코어 절반이 쓰인다. binder 왕복 지연은 대략 두 배가 된다. 백그라운드 서비스도 binder를 쓰므로 쉬는 동안에도 이 비용을 낸다.
- **동시성:** LKL은 사실상 CPU 하나로 돈다. Windows `arch/`는 커널이 여러 CPU에서 동시에 돌도록(SMP) 만들어야 한다.

줄일 방법의 후보(모두 미확인): 커널 없이 처리할 수 있는 가벼운 호출(`clock_gettime` 같은 vDSO)은 격리 칸 안에서 끝내고, binder처럼 자주 도는 경로는 한 번의 exit에 여러 일을 묶는다. 첫 시험은 **WHP exit 왕복 시간과, FLO를 쓸 때 Android의 초당 시스템 콜 수**를 재는 것이다.

## R102. DSX와 지난 결정

새 구조의 커널 exe와 격리 칸은 DSX의 Linux 게스트에도 그대로 쓸 수 있다. 그래서 DSX 저장소를 만드는 일과 함께 결정한다.

### DSX (Desktop Subsystem for Everything, 2026-12-05 논의)

- **목표:** Parallels보다 나은 경험. 다른 OS의 앱을 창 하나씩 호스트 앱처럼 띄우고, 게스트 바탕화면은 두 번째 화면 등에 보여 주며 창은 그 밖으로 뺀다. 바탕화면에서만 되는 기능이 있기 때문이다.
- **게스트는 진짜 OS:** Windows 게스트는 진짜 Windows를 Windows To Go처럼 가볍게. Wine은 경쟁 상대다. 같은 OS끼리의 조합은 뺀다.
- **코어는 두 저장소의 dsx/에:** 게스트 중립 코어는 두 저장소의 `dsx/`에 같은 내용으로 두고, Core sync가 양방향으로 맞춘다(겹치면 DSX 기준). 패키지 의존과 submodule은 쓰지 않는다. 코드는 DSA 안에서 중립 부분(합성기, 창 규칙, 전원, 메모리, 디스크, 업데이트)을 떼어 `dsx/`로 옮기는 방식으로 나뉜다. `session.rs`가 Android 프로토콜에 묶여 있는 것이 걸림돌이다.
- **DSA와 갈리는 원칙:** DSA는 화면 전체를 보여 주는 창을 두지 않지만, DSX는 바탕화면이 핵심 기능이다. 그래서 INTENT와 SPEC은 따로 둔다.

| 호스트 \ 게스트 | Linux | Windows | macOS |
| --- | --- | --- | --- |
| Windows | 1차 | 빼 | 안 함 (사용권) |
| Linux | 빼 | 1차 | 안 함 (사용권) |
| macOS | 2차 | 2차 (라이선스는 사용자 몫, GPU가 큰 일) | 빼 |
| Android, iOS | 보류 | 보류 | 안 함 |

새 구조와의 관계: 커널 exe + 격리 칸 방식은 Linux와 Android 게스트에 공용이다. Windows 게스트는 NT 커널이 비공개라 `arch/`를 바꿀 수 없으므로 VM이 남는다. macOS 게스트(XNU)는 커널 소스가 많이 공개돼 있지만 사용권 때문에 대상이 아니다.

### 지난 결정

- **INTENT_legacy D33 (2026-12-07):** 목표는 항상 켜져 있는 Android. 지킬 경계는 하이퍼바이저 격리, 진짜 Linux 커널, 키와 신원. 허물 경계는 메모리, 전원과 시간, 장치 독점, 네트워크, 파일 복사, 앱별 자원 표시. 새 구조는 진짜 커널과 키를 지키고, 하이퍼바이저 격리는 앱별 격리 칸과 AppContainer로 바꾼다. D33의 "검토한 대안"에서 시스템 콜 비용 때문에 측정 없이 택하지 않는다고 한 길이 이것이다.
- **INTENT_legacy D1:** 전용 VM(HCS). 새 구조가 바꾸는 결정이다.
- **Linux 호스트가 VM을 택한 경위:** 2026-10-16 INTENT는 호스트 커널 위 컨테이너였다. 11-05 구현이 QEMU VM으로 만들어졌고, 11-06 [PR 265](https://github.com/thisisthepy/desktop-subsystem-for-android/pull/265)에서 crosvm으로 바꾸며 INTENT도 VM이 됐다. 소유자 기억으로는 Waydroid와 비교해 보안을 택했다.
- **12-11 측정 (쉬는 DSA):** 실제 RAM 292 MiB, commit 1,015 MiB. Android 사용 약 570 MiB 중 프로세스 118, 파일 캐시 약 220, 게스트 커널과 예약 약 250. 대부분이 VM 안에 OS를 하나 더 둔 비용이다.
- **소유자가 못 박은 것:** 스냅숏 금지, Android 멈추기 금지, 호환 레이어 금지, 앱이 없을 때 실제 RAM 100 MiB 미만.

## R103. 격리 칸에서 시스템 콜 한 번이 나갔다 오는 시간 (2026-12-14)

새 구조에서는 앱의 시스템 콜 하나가 격리 칸을 나갔다 오는 일 한 번이다(R101). 그 시간을 `dsx/syscall/`의 첫 코드로 쟀다. PROJECT의 작업 B0이다.

- **환경:** 소유자 PC. Intel Core Ultra 7 155H, RAM 32 GB, Windows 11 Pro 빌드 26300, rustc 1.99.1, release 빌드. DSA 1.2.x의 VM이 같이 떠 있는 상태다.
- **방법:** `cargo run --release -p dsx-syscall --example cost` (`dsx/syscall/examples/cost.rs`). WHP 격리 칸 하나에 `syscall; jmp` 두 명령을 붙이고, 고치지 않은 그 코드를 ring 3에서 돌린다. 1,000번 돌린 뒤 20만 번의 평균을 낸다. 격리 칸 안에는 커널이 없고, 자기 자신으로 가는 고정 페이지 표와 두 명령(`hlt`, `sysretq`)짜리 시스템 콜 목적지만 있다.

| 재는 것 | 한 번의 시간 |
| --- | --- |
| `syscall`이 목적지의 `hlt`로 나갔다 오기 | 4.6 µs |
| 위에 더해 인자 레지스터 7개를 읽고 결과 1개를 쓰기 | 5.3 µs |
| `syscall`을 없는 명령으로 두고 예외(#UD)로 나갔다 오기 | 5.3 µs |
| 위에 더해 레지스터 읽고 쓰기 | 5.7 µs |
| 목적지를 `hlt` 대신 I/O 포트 쓰기로 바꿔 나갔다 오기 | 4.7 µs |
| 다른 프로세스를 깨우고 그 프로세스가 다시 깨워 주기(이벤트 둘, `SignalObjectAndWait`) | 4.5 µs |

- **읽는 법:** 나가는 방법을 바꿔도 4.6 µs 아래로 내려가지 않는다. `WHvRunVirtualProcessor`가 한 번 돌아오는 값이 바닥이다. 커널이 다른 프로세스이면 넘기고 받는 4.5 µs가 더 붙어, 시스템 콜 하나가 약 10 µs다. 같은 PC의 VM 안에서는 시스템 콜이 VM을 나가지 않으므로 0.1 µs 안팎이다(이 값은 재지 않았다).
- **쉬는 Android:** 초당 113번(R101)이면 초당 약 1 ms다. 문제가 되지 않는다.
- **앱을 쓸 때:** 아래 "초당 시스템 콜 수"에 쟀다.
- **줄일 방법의 후보(모두 미확인, R101과 같다):** 커널 없이 답할 수 있는 호출을 격리 칸 안에서 끝내기, binder처럼 자주 도는 경로를 한 번의 exit로 묶기, 커널을 넘기고 받는 방법을 이벤트보다 싼 것으로 바꾸기.

같이 확인한 것:

- **한 프로세스에 격리 칸 하나:** 한 프로세스가 WHP 파티션을 둘 만들면 둘째의 첫 `WHvMapGpaRange`가 `0xC0370008`로 실패한다(프로세서 수를 1로 해도 같다). 프로세스가 다르면 각각 된다. Microsoft 문서에는 이 제한이 적혀 있지 않다. 그래서 격리 칸은 커널 프로세스가 아니라 그 게스트 프로세스의 호스트 프로세스가 가진다. 설계의 "Android 프로세스마다 호스트 프로세스 하나와 격리 칸 하나"와 맞는다.
- **페이지 표는 쓰기로 붙여야 한다:** 프로세서는 2단계 주소 변환 아래에서 페이지 표를 쓸 때마다 쓰기로 다룬다. 읽기 전용으로 붙이면 첫 명령에서 쓰기 위반으로 나온다. 그래서 고정 페이지를 처음 2 MiB에 두고 사용자 주소에서는 그 2 MiB를 매핑하지 않는다. 앱은 페이지 표와 시스템 콜 목적지에 닿지 못하고, 널 포인터는 그대로 폴트가 난다.
- **모든 예외가 격리 칸을 나온다:** 안에 처리기가 없으므로 예외 exit를 모두 켠다. 0으로 나누기, 없는 명령, 중단점이 그대로 커널 프로세스에 닿아 시그널이 된다.
- **시험:** `dsx/syscall/tests/compartment.rs`의 8개가 이 PC에서 통과한다. 고치지 않은 코드의 `syscall`이 두 방식 모두로 호스트에 닿고, 붙이지 않은 메모리를 읽지 못하고, 읽기로 붙인 메모리에 쓰지 못하고, 데이터로 붙인 메모리를 실행하지 못한다. 하이퍼바이저가 꺼진 컴퓨터(GitHub의 실행기)에서는 이 시험들이 돌지 않고 지나간다.

### 초당 시스템 콜 수 (2026-12-14, 지금 VM 구조)

- **환경:** 같은 PC, DSA 1.2.x(Android 17, x86_64), 앱 창 없이 쉬던 상태에서 시작.
- **방법:** 게스트에서 `perfetto`로 `raw_syscalls/sys_enter`를 시스템 전체에 켜고 받은 추적을 `dsx/syscall/tools/count_syscalls.py`로 셌다. 루트 없이 `adb shell`로 된다. 쉴 때 20초, 그다음 40초 동안 FLO를 `dsa launch`로 띄우고 `dsa tap`으로 3초마다 일곱 번 눌렀다. 추적하는 `traced_probes` 자신의 호출(초당 약 60~500번)이 들어 있다.

| 구간 | 초당 시스템 콜 |
| --- | --- |
| 쉴 때 (20초 평균) | 251 |
| FLO를 띄우는 약 14초 (초마다) | 13,632 ~ 143,564, 대부분 4만~12만 |
| 띄운 뒤 화면이 떠 있는 22초 (초마다) | 1,652 ~ 6,149, 가운데값 약 2,200 |
| 40초 전체 평균 | 25,969 |

40초 전체에서 많은 호출:

| 호출 | 초당 | 몫 |
| --- | --- | --- |
| `ioctl` (그중 binder가 1,601, 나머지 2,450) | 4,051 | 15.6% |
| `futex` | 3,324 | 12.8% |
| `rt_sigprocmask` | 2,354 | 9.1% |
| `read` | 1,567 | 6.0% |
| `rt_sigreturn` | 1,397 | 5.4% |
| `getuid` | 1,377 | 5.3% |
| `gettid` | 1,134 | 4.4% |
| `recvfrom` | 1,062 | 4.1% |
| `newfstatat` | 1,019 | 3.9% |
| `epoll_pwait` | 752 | 2.9% |

- **R103의 시간을 곱하면:** 시스템 콜 하나가 10 µs(나갔다 오기 4.6 + 다른 프로세스로 넘기기 4.5)이면 화면이 떠 있는 동안은 초당 약 22 ms로 CPU 한 개의 2%다. 앱을 띄우는 동안은 초당 0.4~1.4초가 전달에 든다. 지금 FLO의 첫 화면이 2.3초에 뜨는데, 그 사이의 호출 수만큼 늦어진다. 넘기는 비용을 없애 4.6 µs가 되면 절반이다.
- **읽는 법:** 쉴 때와 화면이 떠 있을 때는 이 구조로 충분하다. 문제는 앱을 띄울 때와 그처럼 호출이 몰리는 순간이다.
- **커널 없이 답할 수 있는 호출:** `getuid`, `gettid`, `rt_sigprocmask`가 합쳐 19%다. 격리 칸 안에서 끝낼 수 있는 후보다(`rt_sigprocmask`는 시그널 마스크를 커널과 나눠 써야 해서 확인이 필요하다). `clock_gettime`은 이미 vDSO라 초당 60번뿐이다.
- **재지 않은 것:** 띄우는 동안 프로세스별 몫(끝난 스레드가 42%라 이름을 잇지 못했다), 게임과 동영상 재생, 스크롤이 이어지는 동안의 값.

### 커널 프로세스로 넘기는 길 (2026-12-14)

이벤트 둘로 넘기고 받으면 4.5 µs가 든다(위 표). `dsx/syscall/channel.rs`의 채널은 두 프로세스가 같이 붙인 메모리에 호출을 쓰고, 양쪽이 20 µs 동안은 깨어서 그 메모리를 읽다가 그 뒤에만 잠든다. 같은 PC에서 같은 예제로 쟀다(20만 번 평균).

| 넘기는 방법 | 한 번 넘기고 받는 시간 |
| --- | --- |
| 이벤트 둘 (`SignalObjectAndWait`) | 4.8 µs |
| 채널, 양쪽이 깨어 있을 때 | 0.28 µs |
| 채널, 양쪽이 바로 잠들 때(호출마다 둘 다 깨운다) | 8.6 µs |

- **결과:** 호출이 이어지는 동안 시스템 콜 하나는 나갔다 오기 4.6 µs에 0.3 µs를 더한 약 5 µs다. 앱을 띄울 때의 전달 비용이 절반이 된다.
- **비용:** 깨어 기다리는 쪽은 그 20 µs 동안 CPU를 쓴다. 호출이 멈추면 양쪽이 잠들고 아무것도 돌지 않는다. 오래 막히는 호출(`futex` 대기, `epoll_pwait`)은 부르는 쪽이 20 µs를 헛돌고 잠든다. 막히는 호출이 초당 4천 번이면 CPU 한 개의 8%다. 막힐 것을 커널이 미리 아는 호출에서 바로 잠들게 하는 것은 커널 `arch/`를 쓸 때 한다.

### 격리 칸에 메모리를 붙이고 떼는 시간 (2026-12-14)

설계의 위험 1이다. 같은 PC, `dsx/memory/`의 풀(페이지 파일 구역을 통째로 예약하고 쪽마다 커밋)과 주소 공간으로 쟀다.

| 하는 일 | 시간 |
| --- | --- |
| 한 쪽을 붙이고 다시 떼기 | 40 µs |
| 붙어 있는 구역 안의 한 쪽을 다른 쪽으로 덮어 붙이기(`WHvMapGpaRange` 한 번) | 14 µs |
| 떼기 한 번: 1쪽 / 256쪽 / 4,096쪽 | 14 µs / 95 µs / 210 µs |
| 1,024쪽을 공유하다가 가운데 한 쪽에 사본을 주기(주소 공간 코드로) | 20 µs |

- **덮어 붙이기와 부분 떼기가 된다:** WHP는 붙어 있는 구역 위에 한 쪽을 다시 붙이는 것도, 구역의 일부만 떼는 것도 받는다. 처음에는 구역 전체를 떼고 양쪽을 다시 붙였는데 그때는 사본 하나에 0.3 ms였다. 그래서 주소 공간은 붙일 때 떼지 않고, 뗄 때는 붙어 있는 것만 뗀다.
- **읽는 법:** fork 뒤의 쓰기 한 번은 exit 4.6 µs에 덮어 붙이기 14~20 µs와 쪽 복사가 든다. 진짜 하드웨어의 약 1 µs보다 20배쯤이다. 앱 하나가 뜰 때 사본이 수천 쪽이면 수십 ms다. 떼기는 비싸므로 `munmap`이 잦은 부하(큰 할당을 자주 풀기)는 따로 봐야 한다.

### 격리 칸 하나가 받는 스레드 수 (2026-12-14)

- **한도는 240개다.** WHP는 파티션 하나에 가상 프로세서를 240개까지 만든다. 프로세서 수 속성을 512나 2,048로 두어도 241번째 `WHvCreateVirtualProcessor`가 0xC035000E로 거절된다(속성 100,000은 설정부터 거절). 같은 PC, 같은 빌드에서 쟀다.
- **만들고 지우는 시간:** 가상 프로세서 하나를 만드는 데 약 3 ms(240개에 0.63~0.72초), 지우는 데 약 0.7 ms(240개에 0.16초)다. 진짜 커널의 스레드 만들기(수십 µs)보다 100배쯤 느리다.
- **그래서 한 것:** 스레드가 끝나도 가상 프로세서는 지우지 않고, 다음 스레드가 물려받는다. 물려받을 때 코드가 보는 레지스터를 모두 0으로, 부동 소수점 제어 값(x87 제어 워드 0x037F, MXCSR 0x1F80)을 처음 값으로 되돌린다.
- **남은 문제:** 스레드가 240개를 넘는 프로세스(`system_server`는 200개를 넘나든다)는 스레드마다 자리를 줄 수 없다. 커널 안에서 기다리는 스레드는 코드를 돌리지 않으므로, 자리가 모자랄 때 그런 스레드의 레지스터(확장 상태 포함)를 떠 두고 자리를 넘겨야 한다. `clone`이 부모의 부동 소수점 상태를 그대로 물려주는 것과 시그널 프레임에도 같은 확장 상태 읽기와 쓰기가 필요하다. PROJECT.md "지금 위치"의 남은 것에 적었다.
- **release 빌드에서만 나던 결함:** `WHvGetVirtualProcessorRegisters`와 `WHvSetVirtualProcessorRegisters`는 값 배열이 16바이트에 맞춰져 있다고 보고 읽고 쓴다. `windows-sys`의 `WHV_REGISTER_VALUE`는 8바이트 정렬이라, 최적화된 빌드에서 배열이 8의 홀수 배에 놓이면 호출 안에서 접근 위반(0xC0000005)으로 죽는다. debug 빌드의 시험은 통과했다. 배열을 16바이트 정렬 구조체로 감쌌다.
- **시험:** `dsx/syscall/tests/address_space.rs`. 읽기 전용으로 공유한 쪽에 코드가 쓰면 격리 칸을 나오고, 사본을 붙인 뒤 같은 명령이 다시 돌아 쓰기가 사본에만 들어간다. 떼면 그 주소의 읽기가 폴트로 나온다.
- **안 한 것:** 두 프로세스의 두 격리 칸이 같은 풀을 붙이는 시험(한 프로세스에 격리 칸이 하나라 시험이 프로세스를 둘 띄워야 한다), zygote fork 한 번 전체의 시간(커널 `arch/`가 있어야 잰다).


## R104. Stambha: Apple Silicon용 macOS를 x86-64 PC에서 번역해 돌리는 방법 (2026-12-14)

질문: Stambha는 arm64 전용인 macOS를 x86-64 PC에서 어떻게 돌리는가. 그 방법 가운데 DSX가 참고할 것이 있는가.

답: **VM도 호스트 프로세스도 아니다. PC를 통째로 차지하는 UEFI 프로그램이다.** USB에서 부팅한 `stela.efi`가 펌웨어에서 PC를 넘겨받아, 고치지 않은 macOS(커널 XNU 포함)의 arm64 코드를 블록 단위로 x86-64로 번역해 돌린다. Apple M2 보드는 레지스터 수준의 소프트웨어 모형으로 흉내 내고, PC의 장치는 Linux 드라이버와 Mesa를 그 프로그램 안에 넣어 직접 다룬다. 호스트 OS 옆에서 창으로 뜨는 구조가 아니므로 DSX의 구조와는 반대쪽이다. 참고할 것은 부품 셋이다: arm64에서 x86-64로 가는 번역기, Metal을 Vulkan으로 내리는 드라이버, Linux 커널 소스를 떼어 다른 환경에서 돌리는 패치 묶음.

### 확인한 버전

| 대상 | 버전 |
|---|---|
| Stambha | `garvitsurana271/stambha` `main` `9ba551af` (2026-12-08), 릴리스 0.6.5. 파일 6,414개, Rust 작업 공간(crate 26개) |
| 바탕 | Tyler Smith의 Stela(`tylertms/Stela`). 번역기, Metal 드라이버, Apple 하드웨어 모형이 거기서 왔다. crate와 실행 파일 이름은 아직 `stela-*`, `stela.efi`다 |
| 라이선스 | GPL-2.0-or-later. 부트 프로그램은 Linux 코드를 담아 전체가 GPL-2.0-only다 |
| 하위 모듈 | `gregkh/linux`, Mesa, LLVM, libdrm, `apple-oss-distributions/xnu` |
| 소개 페이지 | `https://garvitsurana271.github.io/stambha/` (2026-12-14 확인) |

### 확인 방법

소개 페이지, README, 0.6.0 릴리스 글을 읽고, GitHub API로 저장소의 파일 목록과 각 crate의 모듈 설명(문서 주석)을 읽었다. **빌드하거나 돌려 보지 않았다.** 아래의 동작은 코드의 설명과 파일 구성에서 읽은 것이고, 속도와 지원 하드웨어는 프로젝트가 말하는 값이다.

### 결과

1. **실행 형태.** 펌웨어가 `\EFI\BOOT\BOOTX64.EFI`로 `stela.efi`를 띄운다. 이 프로그램은 부트 서비스를 끝내고 자기 페이지 표와 예외 처리기를 깐 뒤(`stela-boot/src/paging.rs`), PC의 다른 코어도 직접 깨워 쓴다(`native_smp.rs`). 그 아래에 다른 OS가 없다. 설치는 디스크의 빈 공간에만 하고 Windows나 Linux 파티션은 건드리지 않는다.
2. **번역기(`stela-compiler`).** arm64 기본 블록 하나를 x86-64 함수 하나(`BlockExit function(GuestState *state)`, System V 호출 규약, `RDI`가 게스트 상태)로 만든다. 지원하지 않는 명령은 컴파일 오류이고 인터프리터로 넘어가는 길이 없다. 블록 끝의 분기는 배분기로 돌아가는 것이 기본이고, 0.6.0이 블록 연결, 루프의 레지스터 유지, 번역된 코드 안에서의 주소 공간 전환을 더했다고 한다.
3. **실행 엔진(`stela-engine`).** 네이티브 코드 캐시, 블록 배분, 게스트 메모리와 시스템 상태를 맡는다.
   - 사용자 코드만이 아니라 커널(EL1)까지 번역하므로 MMU를 소프트웨어로 흉내 낸다. VMSAv8-64 걷기 하나(`machine/mmu.rs`)가 명령 가져오기, 그림자 페이지 채우기, 주소 변환 명령, 폴트 보고에 같이 쓰인다. 4 KiB와 16 KiB 단위를 모두 받는다.
   - 게스트 코드는 호스트에게 데이터다. 게스트 매핑은 호스트에서 실행 가능으로 붙지 않는다. 코드가 바뀌면 그 코드에 기댄 블록을 버린다.
   - 게스트 프로세서마다 호스트 코어 하나에서 자기 `Machine`으로 돈다(`machine/engine/parallel.rs`). 게스트 RAM은 같이 쓰고, TLB와 명령 캐시 비우기는 허브로 다른 프로세서에 알린다. 독점 적재와 저장은 호스트의 비교 교환 하나로 바꾼다.
   - 포인터 인증(arm64e)은 소프트웨어 QARMA5로 계산한다(`pauth.rs`).
   - Apple의 문서화되지 않은 행렬 명령(AMX)은 `corsix/amx`의 모형을 옮겨 호스트 명령으로 번역한다.
   - `memmove`, `memset` 같은 자주 도는 라이브러리 함수는 바이트 모양으로 찾아 x86-64 구현으로 바꿔 부른다(HLE). 기본은 꺼져 있다.
4. **번역 결과를 디스크에 둔다.** 블록 번역을 게스트 코드 페이지의 SHA-256으로 찾는 저장소에 남긴다. 네이티브 코드 안의 게스트 주소는 페이지에 상대적으로 저장해 다른 주소에서도 쓴다(`translations.rs`). 그래서 갱신 뒤 첫 부팅만 느리다.
5. **Apple 하드웨어 모형(`stela-soc`).** T8112(M2)의 장치를 레지스터 수준으로 만든다(인터럽트 제어기, DART, 디스플레이 보조 프로세서, SMC, Wi-Fi 칩 등). 구현하지 않은 레지스터는 0으로 읽히지 않고 오류다. macOS는 Apple의 복원 절차 그대로 설치한다(`stela-runtime/src/restore.rs`가 복원 호스트 쪽을 구현). 저장소에 Apple 소프트웨어는 없다고 적는다.
6. **PC의 장치는 Linux 드라이버로(`stela-linux`, `third_party/patches/linux/`).** Linux 커널 소스에 패치 40여 개(`separate-...`, `extract-task-local` 같은 이름)를 붙여 커널의 부분들을 떼어 내고, 그 드라이버가 기대는 커널 서비스(페이지, 태스크, PCI, 대기와 깨우기)를 C 호환 계층(`src/compat/kernel/*.c`)으로 채워 UEFI 프로그램 안에서 돌린다. Wi-Fi는 Linux `rtw89`를 Rust로 옮긴 것이다.
7. **그래픽.** 게스트의 고치지 않은 Metal 프레임워크가 게스트에 넣은 드라이버(`guest/stela-gpu`의 kext와 번들)를 거쳐 호스트의 Metal 장치에 닿는다. 호스트는 Metal 객체와 명령을 Vulkan으로 내리고, 셰이더는 Metal 라이브러리의 AIR를 NIR로 옮기는 자체 컴파일러(`compiler/air_to_nir.c`)로 바꾼다. Vulkan은 `stela.efi`에 같이 링크한 Mesa가 실행한다(NVIDIA는 NVK, Intel은 ANV, AMD는 RADV).
8. **프로젝트가 말하는 상태.** NVIDIA(GTX 16, RTX 20~50)는 동작, AMD와 Intel 그래픽은 실험, 잠자기와 마이크는 아직 없다. 실제 Mac보다 느리다고 적고, 절대 속도 수치는 내지 않는다(0.6.0이 Stela 0.5.0의 약 1.5배라는 상대값만 있다). CPU는 x86-64-v2 이상, RAM 8 GB 이상, Secure Boot는 꺼야 한다.

### DSX와의 관계

- **구조는 가져올 것이 아니다.** Stambha는 호스트 OS를 대신한다. DSX는 호스트 OS 위에서 게스트의 창 하나가 호스트의 창 하나가 되는 구조이고, 게스트 프로세스의 메모리와 파일과 장치를 호스트의 것으로 쓴다. 하드웨어를 레지스터 수준으로 흉내 내는 것은 DSX가 피하는 가상 하드웨어다.
- **번역기의 방향은 DSA가 필요한 방향이다.** R9에서 arm64 앱을 x86-64에서 돌릴 오픈 소스 번역기를 찾았다. 이것은 arm64에서 x86-64로 가는, 실제로 큰 시스템을 돌리는 번역기다. 다만 커널까지 번역하는 시스템 방식이라 소프트웨어 MMU와 보드 모형에 묶여 있고, DSA에 필요한 것은 사용자 코드만 번역하고 시스템 콜을 게스트 커널로 넘기는 방식이다. 블록 번역, 디스크의 번역 저장소, 포인터 인증, 독점 적재와 저장의 처리는 그대로 읽을 만하다.
- **Apple 시스템용 서브시스템(DSG)에 닿는 것.** Metal을 Vulkan으로 내리는 드라이버와 AIR 컴파일러는 x86-64 Windows나 Linux 호스트에서 Apple 게스트의 그래픽을 낼 때 같은 문제를 푼다. arm64e의 포인터 인증과 AMX, 16 KiB 페이지도 그 게스트를 x86-64에서 돌릴 때 반드시 만나는 것들이다.
- **Linux 패치 묶음은 B3의 읽을거리다.** DSX는 진짜 커널 전체를 호스트 프로세스로 돌리고 `arch/`만 새로 쓴다. Stambha는 반대로 커널에서 드라이버가 기대는 부분만 떼어 쓴다. 목적은 다르지만, 커널의 어느 경계가 하드웨어 없이 서는지를 패치 40여 개가 보여 준다.
- **라이선스.** GPL-2.0이라 Apache-2.0인 이 저장소에 코드를 옮겨 올 수 없다(Waydroid와 같은 규칙). 읽고 배우는 것까지다.

### 결정

없다. 조사 기록이다. 확인하지 않은 것: 실제 속도(이 PC나 다른 PC에서 돌려 보지 않았다), 번역기의 사용자 방식 전용 사용 가능성, Metal 드라이버가 통과하는 시험 범위.

## R105. 새 구조에서 Doze를 강제할 것인가: 쉴 때 CPU의 첫 측정 (2026-12-14)

질문: 새 구조에서는 앱 메모리가 호스트 프로세스의 보통 메모리다. 그러면 Doze를 강제할 이유가 남는가. 소유자의 생각은 "쓸 만큼 쓰고 안 쓰는 것은 안 쓰는 것"이다(2026-12-14).

답: **Doze를 강제하면 쉴 때 CPU가 코어 하나의 약 2.5%, 강제하지 않으면 약 6.6%다(둘째 측정, 30분씩 네 구간). 네트워크는 30분에 수십 KiB와 수 MiB로 갈린다.** 첫 측정(3분씩)은 차이가 측정 잡음과 같은 크기였다. 결정은 PROJECT의 Q27에 있다.

### 따져 본 것

Doze는 두 가지 일을 한다.

- **메모리를 돌려주게 하는 일.** VM에서는 게스트가 쉬어야 호스트가 메모리를 되찾았다. 새 구조에서는 안 쓰는 메모리를 호스트가 직접 내보내므로 이 이유는 사라진다.
- **창이 없는 앱을 묶어 두는 일.** 네트워크, 예약 작업, 알람, 동기화를 막는다. 안드로이드 프레임워크 안의 정책이라 새 구조에서도 그대로 있다. 강제하지 않으면 설치된 앱이 창 없이도 주기적으로 깨어난다. 호스트의 다른 프로그램은 그렇게 돈다. Doze를 풀어도 안드로이드가 평소에 하는 제한(앱 대기 버킷, 백그라운드 실행 제한)은 남는다.

Doze를 강제하지 않으면 FR-12의 "놓인 위젯은 `Dozing` 상태에서도 내용을 받아 온다"는 따로 구현할 것이 없다.

### 측정

- **환경:** 소유자 PC(Intel Core Ultra 7 155H, RAM 32 GB, Windows 11 Pro 빌드 26300). DSA 1.2.x 개발 빌드 91, Android 17 x86_64, 게스트 CPU 4개. 사용자가 설치한 앱 27개, 프로세스 206개. 앱 창 하나(Integrity Checker)가 열려 가만히 있는 상태였고, 게스트 화면은 켜져 있었다.
- **방법:** `adb shell`에서 `/proc/stat`의 첫 줄과 `ctxt`를 181초 간격으로 읽어 차이를 냈다. 구간은 셋이다: 그대로(ACTIVE), `cmd deviceidle force-idle deep`(IDLE), `cmd deviceidle unforce`(다시 ACTIVE). 재는 동안 게스트에서 `top` 하나가 같이 돌았다. 끝난 뒤 상태는 처음과 같다(ACTIVE, 강제 없음).

| 구간 | 게스트가 쓴 CPU 시간 | 코어 하나의 몫 | 초당 문맥 전환 |
| --- | --- | --- | --- |
| Doze 없음, 첫째 | 29.5초 | 16.3% | 1,313 |
| Doze 강제 | 15.3초 | 8.4% | 959 |
| Doze 없음, 둘째 | 19.6초 | 10.8% | 1,031 |

- **읽는 법:** Doze를 강제한 구간이 가장 낮다. 그러나 Doze가 없는 두 구간끼리 5.5%p 차이가 나고, 강제 구간과 둘째 구간의 차이는 2.4%p다. 차이가 구간 사이의 흔들림보다 작으므로, 이 값으로 "Doze가 얼마를 아낀다"고 말할 수 없다.
- **이 측정의 한계:** 앱 창이 열려 있었다(DSA가 실제로 Doze를 거는 때는 창이 하나도 없을 때다). 화면이 켜진 채 강제했다. 구간이 3분이라 주기가 긴 작업(동기화, 예약 작업)이 들어가지 않는다. 앱별 몫을 재지 않았다. 지금 VM 구조에서 잰 값이라 새 구조의 시스템 콜 비용(R103)은 들어 있지 않다.
- **제대로 잴 때:** 창이 하나도 없는 상태에서, 구간마다 30분 이상, 앱별 CPU 시간(`/proc/<pid>/stat`)과 네트워크 사용을 같이 잰다. 강제와 해제를 두 번씩 번갈아 한다.

### 둘째 측정: 30분씩 네 구간 (2026-12-14)

- **환경:** 첫 측정과 같은 PC와 빌드(DSA 1.2.x 개발 빌드 91, Android 17 x86_64, 게스트 CPU 4개). 앱 창은 하나도 없고 게스트 화면은 꺼져 있었다. 바탕화면에 위젯 셋이 놓여 있었다. 프로세스는 약 200개, Google Play 서비스가 설치되어 있다.
- **방법:** 게스트 안의 스크립트가 구간의 처음과 끝에 `/proc/stat`(첫 줄과 `ctxt`), `/proc/net/dev`, 모든 프로세스의 `/proc/<pid>/stat`과 uid를 적었다. 구간은 게스트 시계로 30분씩 넷이고 순서는 강제, 해제, 강제, 해제다. 강제는 `cmd deviceidle enable deep; cmd deviceidle force-idle deep`(상태 IDLE), 해제는 `cmd deviceidle unforce; cmd deviceidle disable deep`(상태 ACTIVE)이다. 구간의 처음과 끝에 상태를 적어 구간 내내 그 상태였음을 확인했다. 끝난 뒤 처음 상태(강제, IDLE)로 되돌렸다.

| 구간 | 코어 하나의 몫 | 초당 문맥 전환 | 받은 양 | 보낸 양 |
| --- | --- | --- | --- | --- |
| Doze 강제, 첫째 | 2.9% | 237 | 19 KiB | 0 KiB |
| Doze 없음, 첫째 | 7.3% | 437 | 4,525 KiB | 408 KiB |
| Doze 강제, 둘째 | 2.1% | 209 | 40 KiB | 0 KiB |
| Doze 없음, 둘째 | 5.9% | 376 | 8,815 KiB | 421 KiB |

"코어 하나의 몫"은 게스트의 CPU 넷이 쉬지 않은 시간(idle과 iowait를 뺀 것)을 구간 길이로 나눈 값이다. 네트워크는 `lo`를 뺀 모든 인터페이스의 합이다.

구간의 처음과 끝에 모두 있던 프로세스가 30분 동안 쓴 CPU 시간(초)이다. 많이 쓴 순서로 위에서부터 적었다.

| 프로세스 | 강제 1 | 없음 1 | 강제 2 | 없음 2 |
| --- | --- | --- | --- | --- |
| `system_server` | 11.1 | 12.9 | 6.8 | 9.2 |
| `init` | 9.6 | 5.7 | 4.8 | 7.8 |
| `com.google.android.gms` | 4.1 | 9.3 | 2.2 | 12.0 |
| `dsa-audio` | 4.3 | 3.3 | 3.8 | 5.9 |
| `dsa-channeld` | 2.8 | 2.6 | 2.7 | 2.7 |
| DSA 에이전트 | 1.1 | 1.3 | 0.8 | 1.7 |
| 앱 uid(10000 이상)의 합 | 6.8 | 11.7 | 4.0 | 13.9 |
| 모든 프로세스의 합 | 46.1 | 50.2 | 30.8 | 58.8 |

- **읽는 법:** 강제한 두 구간(2.9%, 2.1%)과 강제하지 않은 두 구간(7.3%, 5.9%)이 겹치지 않는다. 차이는 코어 하나의 약 4%p, 게스트 CPU 넷 전체로는 약 1%p다. 받은 양은 30분에 19~40 KiB와 4.5~8.8 MiB로 갈린다. 강제하면 보낸 양이 0이다.
- **프로세스의 합이 전체보다 작은 까닭:** 표의 합(없음 1에서 50초)은 전체(같은 구간 131초)보다 작다. 구간 안에서 생겼다 끝난 프로세스와 인터럽트 처리 시간은 프로세스 표에 잡히지 않는다. 강제하지 않은 구간에는 새 프로세스가 26개, 강제한 구간에는 9~14개 있었다. 따라서 "어느 앱이 얼마를 쓴다"는 이 표로 다 말할 수 없고, 가장 큰 차이가 Google Play 서비스에서 난다는 것까지만 말할 수 있다.
- **쉬어도 도는 것:** 강제한 구간에도 `system_server`, `init`, `dsa-audio`, `dsa-channeld`가 30분에 3~11초씩 쓴다. Doze와 상관없는 DSA 자신의 몫이다.
- **이 측정의 한계:**
  - 둘째 구간의 끝부터 넷째 구간까지 같은 PC에서 다른 작업(Rust 빌드와 시험, 한때 남은 시험 프로세스 49개)이 돌았다. 게스트가 쓴 CPU 시간은 게스트 안에서 센 것이라 호스트의 부하가 바로 더해지지는 않지만, 영향이 없다고 확인하지는 못했다. 호스트가 조용했던 것은 첫째 구간과 둘째 구간의 앞부분뿐이다.
  - 순서가 한 가지(강제, 해제, 강제, 해제)이고 되풀이가 두 번이다.
  - 지금의 VM 구조에서 잰 값이다. 새 구조에서는 시스템 콜마다 드는 비용(R103)이 더해지므로 절대값은 다를 것이다. 두 상태의 비는 프레임워크의 정책에서 나오므로 방향은 같을 것으로 본다(짐작이다).
  - 설치된 앱의 구성에 따라 달라진다. 이 PC에는 Google Play 서비스가 있고, 프로젝트가 배포하는 이미지에는 없다.

## R106. 낮은 권한 토큰으로 띄운 프로세스가 격리 칸을 만들 수 있는가 (2026-12-14)

질문: 새 구조에서 커널 프로세스는 AppContainer 같은 낮은 권한으로 돌고(INTENT D12), 게스트 프로세스는 저마다 격리 칸(WHP 파티션)을 만든다. 낮은 권한 토큰으로 띄운 프로세스가 WHP를 쓸 수 있는가.

답: **무결성 수준을 낮추고 특권을 뺀 토큰은 된다. 제한 SID를 건 토큰과 권한(capability) 없는 AppContainer는 `WHvCreatePartition`에서 접근이 거부된다.** 어떤 토큰으로 띄울지는 INTENT D12에 정해져 있다(권한을 준 AppContainer). 권한을 준 AppContainer는 된다는 것을 아래 "둘째 측정"에서 쟀다.

### 측정

- **환경:** 소유자 PC(Intel Core Ultra 7 155H, Windows 11 Pro 빌드 26300), 관리자 권한으로 올리지 않은 사용자 세션.
- **방법:** 작은 프로그램이 자기 자신을 토큰을 바꿔 가며 자식으로 띄운다. 자식은 `WHvCreatePartition`, `WHvSetPartitionProperty`(프로세서 수), `WHvSetupPartition`, `WHvCreateVirtualProcessor`, `WHvMapGpaRange`, `WHvRunVirtualProcessor`를 차례로 부르고 처음 실패한 호출과 그 값을 적는다. 그다음 사용자 프로필 폴더에 파일을 하나 써 본다. AppContainer는 `CreateAppContainerProfile`로 프로필을 만들어 재고 `DeleteAppContainerProfile`로 지웠다. 실행 파일이 있는 폴더에는 모든 앱 패키지(`S-1-15-2-1`)의 읽기와 실행을 주었다.

| 토큰 | WHP | 사용자 프로필에 쓰기 |
| --- | --- | --- |
| 부모와 같은 토큰 | 여섯 호출 모두 성공 | 된다 |
| 낮은 무결성 수준(`S-1-16-4096`) | 여섯 호출 모두 성공 | 거부(오류 5) |
| 특권 제거(`DISABLE_MAX_PRIVILEGE`) + 낮은 무결성 수준 | 여섯 호출 모두 성공 | 거부(오류 5) |
| 제한 SID(`S-1-5-12`, Everyone, Users) + 특권 제거 + 낮은 무결성 수준 | `WHvCreatePartition`이 `0x80070005` | 재지 못함 |
| 제한 SID(`S-1-5-12`만) + 특권 제거 + 낮은 무결성 수준 | 프로세스가 시작하지 못함(`0xC0000135`, DLL을 읽지 못함) | 재지 못함 |
| AppContainer, 권한 없음 | `WHvCreatePartition`이 `0x80070005` | 재지 못함 |

- **프로필 없는 AppContainer:** `DeriveAppContainerSidFromAppContainerName`으로 만든 SID만으로 띄우면 `CreateProcessW`가 오류 2로 실패한다. 프로필을 만들면 시작한다.
- **읽는 법:** 낮은 무결성 수준은 쓰기를 막지만 읽기는 막지 않는다. 그 토큰의 프로세스는 사용자 파일을 읽을 수 있다. 읽기까지 막는 두 방법(제한 SID, AppContainer)은 이 측정에서 파티션을 만들지 못했다.
- **재지 않은 것:** 파티션을 만들게 해 주는 AppContainer 권한(capability)이 있는지. 하이퍼바이저 장치의 접근 목록을 읽어 보지 않았다. 부모가 AppContainer일 때 자식이 그 밖으로 나갈 수 없다는 것은 Windows의 규칙으로 알고 있을 뿐 이 측정으로 확인하지 않았다. 다른 Windows 빌드.

### 설계에 주는 뜻

- 격리 칸을 만드는 것은 게스트 프로세스다. 게스트 프로세스가 권한 없는 AppContainer 안에 있으면 격리 칸을 만들지 못한다.
- 커널 프로세스를 AppContainer에 넣고 게스트 프로세스를 그 자식으로 띄우면 자식도 같은 AppContainer에 들어간다. 그러면 위와 같은 이유로 격리 칸을 만들지 못한다.
- 따라서 지금 아는 것으로 되는 길은 둘이다. 게스트 프로세스를 서비스(`dsa-hostd`)가 낮은 무결성 수준과 특권 없는 토큰으로 띄우고 커널 프로세스와 잇는 길, 또는 파티션을 만들 수 있는 AppContainer 권한을 찾는 길이다. 둘째는 있는지부터 조사해야 한다.

### 둘째 측정: 파티션을 만들게 해 주는 AppContainer 권한 (2026-12-14)

질문: 첫 측정이 남긴 것. 권한 없는 AppContainer는 파티션을 만들지 못했다. 만들게 해 주는 권한(capability)이 있는가.

답: **있다. `hypervisorPlatform` 권한을 준 AppContainer는 파티션을 만들고, 사용자 폴더는 읽지 못한다.**

- **환경:** 첫 측정과 같다.
- **방법:** WHP가 여는 장치 `\\.\VidExo`를 `READ_CONTROL`로 열어 접근 목록을 읽었다. 거기 있는 권한 SID를 임시 AppContainer(`CreateAppContainerProfile`로 만들고 재고 지웠다)의 `SECURITY_CAPABILITIES`에 넣어 자식을 띄우고, 자식이 첫 측정의 WHP 호출과 사용자 폴더 목록 읽기를 했다. 권한의 이름은 `DeriveCapabilitySidsFromName`에 후보 이름을 넣어 같은 SID가 나오는 것을 찾았다.
- **장치의 접근 목록:** `D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;0x1201bf;;;AU)(A;;0x1201bf;;;S-1-15-3-1024-1350733694-1533467442-3402045280-1710179238-1008639688-2282869650-3611451526-669908847)`. SYSTEM과 관리자는 모든 권한, 인증된 사용자와 권한 SID 하나는 읽기와 쓰기다. 그 SID는 이름 `hypervisorPlatform`에서 나온다(대소문자는 가리지 않는다).

| AppContainer | `WHvCreatePartition` | 프로세서 수, `WHvSetupPartition`, `WHvCreateVirtualProcessor`, `WHvMapGpaRange` | 사용자 프로필 폴더와 문서 폴더의 목록 |
| --- | --- | --- | --- |
| 권한 없음 | `0x80070005` | 하지 못함 | 거부(오류 5) |
| `hypervisorPlatform` | 성공 | 모두 성공 | 거부(오류 5) |

- **읽는 법:** 첫 측정의 "읽기까지 막는 방법은 파티션을 만들지 못한다"는 권한을 주지 않았을 때의 결과다. 권한을 주면 AppContainer 하나로 둘 다 된다. 커널 프로세스와 게스트 프로세스가 같은 AppContainer에 있어도 되므로, "커널 프로세스의 자식은 같은 AppContainer에 들어간다"는 것이 더는 걸림돌이 아니다.
- **재지 않은 것:** `WHvRunVirtualProcessor`로 코드를 돌리는 것(첫 측정의 여섯째 호출), AppContainer 안의 부모가 띄운 자식에서의 결과, 풀의 섹션 핸들을 그 자식에게 넘기는 것, 이 권한을 가진 프로그램을 배포할 때의 조건(MSIX 매니페스트가 아닌 설치기에서 프로필을 만드는 방식), 다른 Windows 빌드.

### 셋째 측정: 그 AppContainer 안에서 지금 있는 코드가 도는가 (2026-12-14)

질문: 둘째 측정이 남긴 것. 코드를 실제로 돌리는 것, AppContainer 안의 부모가 띄운 자식, 풀의 핸들을 자식에게 넘기는 것.

답: **모두 된다. `dsx-syscall`과 `dsx-process`의 시험 프로그램을 `hypervisorPlatform` 권한의 AppContainer 안에서 그대로 돌리면 전부 통과한다.**

- **환경:** 첫 측정과 같다. develop의 커밋 `e1dafd043`(PR 1482의 병합)에서 지은 시험 프로그램.
- **방법:** 작은 실행기가 임시 AppContainer를 만들고(재고 지웠다) 그 안에서 시험 프로그램을 띄운다. 권한 없이 한 번, 권한을 주고 한 번. 시험 프로그램과 그 폴더에는 모든 앱 패키지의 읽기와 실행을 주었고 재고 거두었다. 시험이 건너뛰어졌는지는 `--nocapture`로 "skipped" 줄을 세어 보았다.

| 시험 프로그램 | 권한 없음 | `hypervisorPlatform` |
| --- | --- | --- |
| `dsx-syscall`의 `compartment` (18개) | 18개 모두 건너뜀(하이퍼바이저를 쓸 수 없다고 봄) | 18개 통과, 건너뜀 0 |
| `dsx-syscall`의 `address_space` (1개) | 건너뜀 | 통과 |
| `dsx-process`의 `guest` (9개) | 8개 건너뜀 | 9개 통과, 건너뜀 0 |

- **읽는 법:** `compartment` 시험은 격리 칸에서 코드를 돌리고 시스템 콜과 폴트로 나오는 것을 본다. `guest` 시험은 AppContainer 안의 시험 프로그램이 `dsx-process-host`를 자식으로 띄우고, 풀과 채널의 핸들을 넘기고, 자식이 자기 격리 칸에서 코드를 돌린다. 자식은 부모의 AppContainer와 권한을 물려받아 격리 칸을 만들었다.
- **재지 않은 것:** MSIX가 아닌 설치기로 설치한 프로그램이 이 권한을 가진 AppContainer를 실제로 만들어 쓰는 절차(프로필을 누가 언제 만드는지, 서비스가 SYSTEM에서 그 안으로 프로세스를 띄우는 것), 커널 프로세스가 그 안에서 필요한 다른 자원(소켓, 파일, 창)에 닿는 것, 다른 Windows 빌드.

## R107. 커널 `arch/`를 Windows 사용자 모드 프로그램으로 빌드하는 방법과 그 `arch/`가 해야 할 일 (2026-12-14)

PROJECT의 B3("커널 `arch/`")는 빌드 방법을 먼저 조사해 적고 시작한다고 한다. 이 절이 그 조사다. 코드는 짓지도 돌리지도 않았다. 모든 내용은 소스를 읽은 것이고, 읽은 것과 추론한 것을 나눠 적는다.

### 질문

1. 안드로이드 공통 커널(ACK)을 새 `arch/`로 `dsa-kernel.exe` 안에서 도는 Windows 사용자 모드 프로그램으로 어떻게 빌드하는가.
2. 그 `arch/`는 정확히 무엇을 제공해야 하는가. 각 부분에 이미 있는 `dsx` 호출은 무엇이고 빠진 것은 무엇인가.

### 답 (요약)

- **빌드 방법은 (가) ELF 적재를 권한다.** 커널은 보통의 Linux 도구(clang/LLVM, Kbuild, `vmlinux.lds`)로 x86-64 ELF를 만들고, `dsa-kernel.exe`가 그 ELF를 자기 프로세스에 올려 부른다. 호스트 쪽(UML의 `os-Linux/`에 해당)은 Rust로 쓴 네이티브 Windows 코드이고, 커널은 좁은 함수 표 하나로만 그것을 부른다. 경계의 호출 규약은 표의 함수형에 `__attribute__((ms_abi))`를 달거나, Rust 쪽을 `extern "sysv64"`로 써서 맞춘다.
- **(나) PE/COFF 직접 빌드는 권하지 않는다.** 커널 공통 코드의 인라인 어셈블리와 헤더가 ELF 섹션 문법(`.pushsection ...,"a"`, `@progbits`, `.type`)과 링커 스크립트의 시작·끝 심볼에 기대므로, `arch/` 밖의 공통 파일을 고쳐야 한다. LKL조차 64비트 Windows에서는 Cygwin GCC와 패치한 binutils로 빌드한다(아래 근거).
- **`arch/`의 모양은 UML을 따른다.** 커널 CPU마다 호스트 스레드 하나, 태스크 전환은 스택 바꾸기, 인터럽트는 "CPU마다 걸린 표시 + 깨우기", 물리 메모리는 풀(`dsx_memory::Pool`), 페이지 표의 변경은 `dsx_memory::Change` 큐, 시스템 콜과 폴트는 채널(`dsx_syscall::Channel`)의 `Request`. UML의 seccomp 모드(6.16부터)는 우리 채널과 거의 같은 구조(공유 페이지에 레지스터, futex로 깨우기)라서 가장 가까운 본보기다.
- **SMP는 mainline UML에 6.19에서 처음 들어갔고, 커널 쪽만이다.** 고정할 후보인 android17-6.18에는 없다. 우리는 `arch/`를 새로 쓰므로 방식만 참고한다.
- **라이선스:** UML과 LKL의 코드를 우리 `arch/` 파일에 옮겨 오면 그 파일은 GPL-2.0-only가 되어 "GPL-2.0-only OR Apache-2.0"을 쓸 수 없다. 방식만 읽고 코드는 새로 쓴다. 또 `dsa-kernel.exe`에 같이 링크되는 Rust 크레이트는 GPL-2.0과 섞일 수 있는 라이선스(MIT, BSD 등)로 받아야 한다. Apache-2.0만 주는 크레이트는 GPL-2.0-only와 한 실행 파일로 묶을 수 없다(추론, 아래 "모르는 것" 9).

### 조사한 것

#### 0. 커널 판

- **확인:** 저장소의 `dsa/kernel/wsl-kernel.tag`는 `linux-msft-wsl-6.18.64.1`이다. 이것은 `preview`의 VM 커널이고, 새 구조의 ACK 판은 아직 어디에도 고정되어 있지 않다. `dsx/kernel/`도 아직 없다.
- **확인:** ACK의 현재 분기는 android16-6.12(지원 종료 2029-07-01)와 android17-6.18(분기 2025-11-30, 지원 종료 2030-07-01)이다. android17-6.18의 2026-06 릴리스 빌드는 6.18.21이다(source.android.com).
- **권고:** android17-6.18. 가장 새 LTS이고, 지금 VM 커널도 6.18이라 설정 지식을 그대로 옮긴다. 아래 UML 인용은 6.12(구조 설명), 6.18(seccomp 모드), 6.19(SMP)를 읽었다.

#### 1. UML이 하는 일과 우리의 대응

UML의 진입은 `arch/um/os-Linux/main.c`의 `main()`이 `linux_main()`(`arch/um/kernel/um_arch.c`)을 부르고, 그것이 `start_uml()`(`arch/um/kernel/skas/process.c`)로 `start_idle_thread()`(`arch/um/os-Linux/skas/process.c`)에 들어가, 그 스택에서 `start_kernel_proc()`가 `start_kernel()`을 부르는 순서다(6.12에서 함수 이름 확인). 아래 표의 "있는 것"은 이 저장소의 `dsx/`에 지금 있는 이름이다.

| UML의 부분 (파일, 함수) | 하는 일 | 우리의 대응: 있는 것 | 빠진 것 |
| --- | --- | --- | --- |
| 시작: `os-Linux/main.c` `main()`, `kernel/um_arch.c` `linux_main()`, `setup_arch()`, `skas/process.c` `start_uml()` | 호스트 프로그램의 `main`에서 명령 줄과 메모리 크기를 읽고 `start_kernel()`로 들어간다 | 없음 | `dsa-kernel.exe`의 ELF 적재기, 진입 함수 `arch_entry(host_table, cmdline)`, `setup_arch()` |
| 물리 메모리: `os-Linux/mem.c` `create_mem_file()`, `make_tempfile()`, `kernel/physmem.c` `setup_physmem()`, `map_memory()`, `phys_mapping()` | 물리 메모리를 호스트 임시 파일 하나로 만들고 커널 주소 공간에 통째로 매핑한다. 사용자 프로세스에는 같은 파일의 조각을 매핑한다 | `Pool::create`, `Pool::commit`, `Pool::address`, `Pool::handle`. 풀은 섹션 하나(`SEC_RESERVE`)이고 모든 게스트 프로세스가 같은 것을 연다. UML의 메모리 파일과 같은 자리다 | 쓰지 않게 된 페이지를 호스트에 돌려주는 호출. `pool.mingw.rs`에는 `MEM_COMMIT`만 있고, `SEC_RESERVE` 섹션의 뷰는 `VirtualFree(MEM_DECOMMIT)`로 되돌릴 수 없다(추론). 버디 할당기가 페이지를 놓을 때 부를 길이 필요하다("모르는 것" 3) |
| 페이지 표 동기화: `kernel/tlb.c` `um_tlb_sync()`, `update_pte_range()`..`update_p4d_range()`, `kern_map()`, `kern_unmap()`, `kern_mprotect()`, `flush_tlb_mm()` | 커널이 쓴 진짜 Linux 페이지 표를 훑어, 바뀐 항목만 호스트의 `mmap`/`munmap`/`mprotect`로 사용자 프로세스에 반영한다. 6.12부터는 바뀐 항목에 표시를 하고 사용자 코드로 돌아가기 직전에 모아 처리한다 | `Change::Map`, `Change::Unmap`, `Changes::push`, `Changes::take`, `AddressSpace::apply`, `Attach::attach`/`detach`, `Reply::Apply`. 게스트 프로세스가 코드를 돌리기 전에 큐를 적용하는 것까지 있다(`dsx/process/guest.rs`) | `arch/`의 `set_pte_at`, `pte_clear`, `flush_tlb_*`, `update_mmu_cache`를 `Change`로 바꾸는 C 코드. PTE의 "물리 주소"는 풀 안의 오프셋으로 둔다 |
| 호스트 호출 묶음: `os-Linux/skas/mem.c` `syscall_stub_alloc()`, `do_syscall_stub()`, `syscall_stub_flush()`, `map()`, `unmap()`, `protect()` | 사용자 프로세스 쪽 stub에게 시킬 `mmap`들을 공유 페이지에 쌓았다가 한 번에 실행시킨다 | `Changes` 큐가 정확히 이 자리다. 큐가 차면 `Reply::Apply`로 비운다 | 없음(형식만 C 쪽에 맞추면 된다) |
| A/D 비트 흉내: `tlb.c`의 `update_pte_range()`는 young이 아니면 읽기도 쓰기도 막고, dirty가 아니면 쓰기를 막아 매핑한다(6.12에서 읽음) | 하드웨어가 접근·더러움 비트를 세우지 않으므로 첫 접근과 첫 쓰기를 폴트로 잡아 비트를 세운다 | `Request::Memory { address, write, execute }`가 폴트를 준다 | `arch/`의 폴트 처리(`handle_page_fault` 쪽)에서 young/dirty를 세우는 코드. WHP의 더러운 페이지 비트맵(`WHvQueryGpaRangeDirtyBitmap`)은 나중의 최적화 후보(미확인) |
| 주소 공간 하나 = 호스트 프로세스 하나: `kernel/skas/mmu.c` `init_new_context()`, `destroy_context()`, `os-Linux/skas/process.c` `start_userspace()`, `__switch_mm()` | `mm`마다 stub 프로세스를 하나 띄운다. 전환 때는 어느 stub에 말할지만 바꾼다 | `Guest::start`(호스트 프로세스, 풀 핸들, 첫 채널, 멈춤 선, 변경 큐), `Guest::wait`, `Tie` | `init_new_context()`에서 `Guest::start`를 부르는 길. `exec`가 새 `mm`을 만들 때 같은 호스트 프로세스에서 격리 칸을 버리고 새로 만들 수 있는지(R103: 한 프로세스에 파티션 둘은 실패) 모른다("모르는 것" 5) |
| 사용자 실행 고리: `os-Linux/skas/process.c` `userspace()`, `wait_stub_done()`, `wait_stub_done_seccomp()`, `get_skas_faultinfo()`, `handle_trap()`, `kernel/skas/syscall.c` `handle_syscall()`, `kernel/trap.c` `segv()` | CPU 스레드가 stub을 돌리고 멈출 때까지 기다린 뒤, 멈춘 이유(시스템 콜, SIGSEGV, 그 밖의 시그널)에 따라 커널 코드를 부르고 다시 돌린다. ptrace 모드는 `PTRACE_SYSEMU`, seccomp 모드(6.16)는 stub 안의 SIGSYS 처리기가 레지스터를 공유 페이지에 쓰고 futex로 커널을 깨운다 | `Channel::next`(커널 쪽이 `Request` 받기), `Channel::reply`, `Request::Syscall(Call)`, `Request::Memory`, `Request::Fault { vector }`, `Reply::Return`, `Reply::Resume`, `Reply::WantFrame`/`SetFrame`, `Request::Frame`. 채널은 20 µs 돌며 기다린 뒤 이벤트로 잠든다(R103: 깨어 있을 때 0.28 µs) | 기다리는 동안 그 CPU의 인터럽트에도 깨어나는 대기. 지금 채널은 이벤트 하나만 기다린다(`channel.mingw.rs`의 `WaitForSingleObject`). CPU의 인터럽트 이벤트와 같이 기다리는 `next_or(cpu_event)`가 필요하다 |
| 스레드와 전환: `kernel/process.c` `__switch_to()`, `new_thread_handler()`, `fork_handler()`, `copy_thread()`, `os-Linux/skas/process.c` `new_thread()`, `switch_threads()` (setjmp/longjmp, `arch/x86/um/setjmp_64.S`) | 커널 태스크마다 커널 스택을 두고, CPU 스레드 하나 위에서 스택을 바꿔 가며 돈다 | 커널 쪽에는 없음. 게스트 쪽은 `Reply::Spawn`, `Request::Spawned`, `Request::Start { place }`로 새 사용자 스레드를 만든다 | `__switch_to`의 스택 바꾸기(어셈블리 몇 줄), `copy_thread()`에서 사용자 스레드면 `Reply::Spawn`, 새 프로세스면 `Guest::start`와 COW 매핑. Windows에서 스택을 바꿀 때의 문제는 3절 |
| IRQ = 시그널: `os-Linux/signal.c` `sig_handler()`, `hard_handler()`, `block_signals()`, `unblock_signals()`, `um_set_signals()`, `mark_sigio_pending()`, `kernel/irq.c` `do_IRQ()`, `sigio_handler()`, `init_IRQ()` | `local_irq_disable`은 호스트 시그널을 막는 것이 아니라 "막힘" 표시만 하고, 그동안 온 시그널은 걸어 두었다가 `unblock_signals()`에서 다시 처리한다. 입출력은 SIGIO, 타이머는 SIGALRM | 없음 | CPU마다 "걸린 인터럽트" 비트와 깨우기 이벤트. `arch_local_irq_restore`와 사용자 코드로 돌아가는 길에서 비트를 처리한다. 돌고 있는 커널 코드를 비동기로 끊는 방법은 Windows에 시그널이 없어 따로 정해야 한다("모르는 것" 1) |
| 타이머와 시계: `kernel/time.c` `timer_handler()`, `itimer_one_shot()`, `itimer_next_event()`(clockevent), `os-Linux/time.c` `os_timer_create()`, `os_timer_one_shot()`, `os_nsecs()`, `os_idle_sleep()` | 호스트 POSIX 타이머로 clockevent를, `clock_gettime`으로 clocksource를 만든다 | 없음 | 호스트 표의 `timer_oneshot(cpu, ns)`(고해상도 대기 타이머, `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`), `now_ns()`(QPC 또는 불변 TSC). 확인하지 않은 Windows API 이름은 추론이다 |
| 쉬기: `kernel/process.c` `arch_cpu_idle()`, `um_idle_sleep()` | 할 일이 없으면 다음 타이머까지 호스트에서 잔다 | 없음 | CPU 이벤트와 타이머를 같이 기다리는 `idle_wait(cpu)`. Doze 측정(R105)의 쉴 때 CPU는 여기의 깨어남 수로 정해진다 |
| 시그널 전달: `arch/x86/um/signal.c` `setup_signal_stack_si()`, `copy_sc_to_user()`, `copy_ucontext_to_user()`, `arch/um/kernel/signal.c` `do_signal()`, `handle_signal()` | 사용자 스택에 rt 시그널 프레임(레지스터와 FPU 상태)을 만들고 레지스터를 처리기로 바꾼다. `rt_sigreturn`에서 되돌린다 | `Reply::WantFrame` + `Request::Frame`(레지스터 20개, `x86_64::FRAME`), `Reply::SetFrame`, `Thread::extended`/`set_extended`(표준형 XSAVE), `Guest::stop`(돌고 있는 스레드에 시그널을 넘길 때) | 확장 상태를 채널로 커널 쪽에 넘기는 일(PROJECT B행의 "남은 것"에 이미 있다). 사용자 메모리에 프레임을 쓰는 것은 아래 uaccess로 된다 |
| 사용자 메모리 읽고 쓰기: `kernel/skas/uaccess.c` `virt_to_pte()`, `maybe_map()`, `do_op_one_page()`, `raw_copy_from_user()`, `raw_copy_to_user()`, `strncpy_from_user()`, `arch_futex_atomic_op_inuser()` | 커널이 자기 페이지 표를 훑어 물리 페이지를 찾고, 물리 메모리 매핑을 통해 직접 읽고 쓴다. 없는 페이지면 폴트 처리를 커널 안에서 불러 채운다. 호스트 폴트에 기대지 않는다 | `Pool::address`, `AddressSpace::lookup`(게스트 쪽) | 같은 방식의 C 코드. 이 방식이면 `copy_from_user`가 호스트 예외를 쓰지 않으므로, Windows의 예외 처리는 커널 버그(`BUG()`, 잘못된 포인터)에만 쓰인다. `futex`의 원자 연산도 풀 매핑 위에서 그대로 된다 |
| fork: `copy_thread()`, 일반 코드의 `copy_page_range()` | 커널 공통 코드가 COW를 정하고 PTE를 읽기 전용으로 바꾼다. UML은 그 결과를 `um_tlb_sync()`로 반영할 뿐이다 | B2의 COW 시험, `Pool::copy`, `Change::Map`의 access 바꾸기 | 없음(공통 코드가 한다). 비용은 B2에서 잰다 |
| stub 페이지: `kernel/skas/stub.c` `stub_syscall_handler()`, `kernel/skas/stub_exe.c`, `stub_exe_embed.S`(6.13 이후), `arch/x86/um/shared/sysdep/stub_64.h` | 사용자 주소 공간 위쪽에 stub 코드와 데이터 페이지를 두고, 그 코드가 호스트 시스템 콜을 대신 낸다. seccomp 모드는 stub을 별도 실행 파일로 띄운다 | 게스트 호스트 프로세스 자체(`dsx/process/guest.rs`)와 격리 칸의 고정 페이지(`x86_64::fixed_pages`, 처음 2 MiB, 시스템 콜 목적지 `hlt; sysretq`). 우리의 stub은 격리 칸 밖에 있어서 사용자 주소를 차지하지 않는다 | 없음. UML보다 낫다: 사용자 주소 공간에 stub 페이지가 없다 |
| 시스템 콜 표: `arch/x86/um/sys_call_table_64.c`, `arch/x86/entry/syscalls/syscall_64.tbl` | x86-64 사용자 ABI를 그대로 쓴다 | `Call { number, arguments }` | 같은 방식의 표. UML처럼 x86 uapi 헤더(시스템 콜 번호, `sigcontext`, `ptrace` 레지스터)를 우리 `arch/` 안의 x86 하위 폴더에서 끌어 쓴다 |
| vDSO | 6.19에서 정리됨(머지 커밋에 "vDSO cleanups") | B1의 "vDSO의 시간은 안에서 끝낸다" | vvar 페이지를 풀에 두고 모든 격리 칸에 읽기로 붙이기 |

UML의 seccomp 모드(`os-Linux/skas/process.c`의 `wait_stub_done_seccomp()`, `using_seccomp`, `FUTEX_IN_CHILD`; 6.18에서 읽음)는 stub이 SIGSYS 처리기에서 레지스터를 공유 페이지에 쓰고 `FUTEX_WAKE`로 커널을 깨우고 `FUTEX_WAIT`로 답을 기다린다. 우리 `Channel`의 `Slot`(상태, 양쪽 잠듦 표시, 레지스터 40워드)과 같은 생각이다. 다른 점은 둘이다. 우리는 커널이 다른 프로세스에 직접 `mmap`을 시킬 수 없어 변경 큐를 게스트 쪽이 적용하고, 사용자 코드는 호스트 프로세스가 아니라 그 안의 WHP 격리 칸에서 돈다.

#### 2. SMP

- **확인:** mainline UML은 오랫동안 단일 CPU였다(2002년 SMP 패치가 있었으나 사라졌고 2007년 메일링 리스트에서 "지원하지 않음"). Tiwei Bie의 "um: Add SMP support" 연재(v2 2025-08, v4 2025-10)가 6.19 병합 창에 들어갔다. Linus가 2025-12-06 `uml-for-linux-6.19-rc1`을 병합했고, 머지 메시지는 "initial SMP support (only kernel)"이다. 6.19는 2026-02-08에 나왔다. 6.19 트리에 `arch/um/os-Linux/smp.c`와 `arch/um/kernel/smp.c`가 있고 6.18에는 없다(GitHub에서 폴더 목록 비교).
- **확인(커버 레터):** 가상 CPU마다 호스트 스레드 하나. IPI는 실시간 시그널. 타이머는 CPU마다(`time.c`, `time-internal.h`). 쉬기는 일반 idle 스레드와 `need_resched` 기반. 스핀락은 하위 아키텍처(`arch/x86/um/asm/spinlock.h`). 제약: 한 프로세스의 사용자 스레드들은 여전히 단일 스레드 stub 하나에서 돌아, 같은 프로세스의 스레드끼리는 동시에 돌지 않는다. Kconfig 기본값은 꺼짐.
- **우리 쪽에서 필요한 것(추론):**
  - **CPU = 호스트 스레드.** 커널 CPU 수는 호스트 논리 프로세서 수로 둔다. 사용자 모드인 태스크도 CPU 하나를 차지한다(UML과 같고, 진짜 하드웨어와 같다). CPU 스레드는 그동안 그 태스크의 채널에서 기다린다. 그래서 동시에 도는 게스트 스레드는 커널 CPU 수를 넘지 않고, 리눅스 스케줄러의 회계가 맞다. 우리 격리 칸은 스레드마다 가상 프로세서가 있어서 UML의 "같은 프로세스 스레드는 동시에 못 돈다" 제약이 없다.
  - **선점:** 타이머 인터럽트에서 `need_resched`이면 `Guest::stop(place)`로 사용자 스레드를 격리 칸에서 꺼내고, `Request::Stopped`(또는 먼저 온 다른 요청)를 받은 뒤 `schedule()`한다. `Guest::stop`과 `Request::Stopped`는 이미 있다. 그 왕복 시간은 재지 않았다.
  - **per-CPU:** x86 커널은 `%gs`로 per-CPU에 닿지만 Windows x64에서 `GS`는 TEB이므로 건드릴 수 없다. `asm-generic/percpu.h`(`__per_cpu_offset[]`)를 쓰고, CPU 번호와 `current`는 `thread_info`나 호스트 스레드의 TLS 칸에서 읽는다. ELF 코드에서 Windows TLS를 쓰려면 TEB의 `TlsSlots`를 직접 읽는 방법이 있다(오프셋은 추론, "모르는 것" 7).
  - **IPI:** 대상 CPU의 "걸린 인터럽트" 비트를 원자적으로 세우고 그 CPU의 이벤트를 깨운다. 대상이 채널이나 idle에서 자고 있으면 바로 깨고, 커널 코드를 돌고 있으면 다음 인터럽트 허용 지점에서 본다.
  - **쉬기:** `NO_HZ_IDLE`로 쉬는 CPU에는 틱이 없다. 사용자 모드에서 오래 도는 태스크를 위한 `NO_HZ_FULL`은 나중 일이다.
  - **선점 모델:** 돌고 있는 커널 코드를 비동기로 끊는 길이 확인되기 전에는 `PREEMPT_NONE` 또는 `PREEMPT_VOLUNTARY`로 시작하고, 인터럽트는 허용 지점에서 처리한다. GKI 기본은 `PREEMPT=y`다. 비동기로 끊는 후보는 3절 (가)의 4번째 항목.

#### 3. Windows에서 빌드하는 방법

공통 사실(확인): Kbuild는 POSIX 호스트(make, bash, 호스트 C 컴파일러로 `scripts/`의 도구를 짓는다)가 있어야 돈다. 어느 방법이든 커널 빌드는 Linux(CI의 Ubuntu 실행기나 WSL)에서 한다. 이 PC의 git bash PATH에는 `clang`, `ld.lld`, `lld-link`가 없다. Visual Studio나 WSL 안에 있는지는 확인할 것.

**(가) ELF로 빌드하고 `dsa-kernel.exe`가 올린다 (권고)**

- 빌드: 우리 `arch/`(이름 예: `arch/dsx`)로 `make ARCH=dsx LLVM=1`. 결과는 `-ffreestanding -mno-red-zone -mcmodel=` 등 커널 기본 플래그로 지은 x86-64 ELF다. libc를 링크하지 않는다(UML은 glibc를 링크하지만 우리 호스트 층은 ELF 밖에 있다). 형식은 재배치 정보가 `R_X86_64_RELATIVE`뿐인 static PIE나, LKL처럼 `ld -r`한 재배치 가능 객체 하나가 후보다. Windows의 ASLR과 겹치지 않도록 적재기가 주소를 고르고 재배치를 적용한다.
- 공통 코드는 바꾸지 않는다. 섹션, initcall, `__ksymtab`, 모듈, static key, alternatives, per-CPU 섹션이 모두 평소의 ELF 링커 스크립트로 된다. 커널 모듈은 Android가 쓰는 GKI 모듈을 우리가 싣지 않으므로 `MODULES=n`으로 시작할 수 있다.
- 경계의 ABI 문제와 처리:
  1. **호출 규약:** 커널은 SysV, Windows는 Microsoft x64(인자 레지스터, 32바이트 shadow space, XMM6~15 보존)다. 표의 함수형에 `__attribute__((ms_abi))`를 달면 clang이 경계에서 바꾼다. 반대 방향(호스트가 커널의 진입점, 스레드 시작점을 부를 때)은 Rust의 `extern "sysv64"`로 부른다. 커널 코드는 `-mgeneral-regs-only`라 XMM 보존 문제는 경계에서만 생긴다.
  2. **스택:** 커널 태스크 스택(기본 16 KiB)은 커널이 할당한 메모리다. 그 스택에서 Win32 API나 Rust 코드를 부르면 (i) TEB의 `StackBase`/`StackLimit`과 맞지 않아 `RtlUnwindEx`가 실패하고, (ii) Win32 API가 16 KiB 안에 들지 않을 수 있다. LKL PR #630이 "스레드 스택 사이를 뛸 때 `RtlUnwindEx()`가 실패해 MinGW의 SEH 없는 setjmp를 쓴다"고 적었다(확인). 그래서 모든 호스트 호출은 표의 작은 트램펄린이 CPU 스레드 자신의 스택(Windows가 만든 스택)으로 옮겨 부른다. 커널 코드는 호스트 스택을 쓰지 않고, 호스트 코드는 커널 스택을 쓰지 않는다.
  3. **red zone:** 커널은 원래 `-mno-red-zone`이다. Windows x64 ABI에는 red zone이 없다. 문제없다.
  4. **인터럽트와 비동기 끊기:** Windows에는 스레드로 가는 시그널이 없다. 후보는 셋이다. (a) 허용 지점에서만 처리(UML의 `unblock_signals()`가 걸린 시그널을 다시 처리하는 방식과 같다). (b) `QueueUserAPC2`의 special user APC(Windows 11에서 문서화, 경고 가능 대기 없이 끼어든다. 이 조사에서 문서를 다시 읽지 않았다). (c) `SuspendThread` + `GetThreadContext`/`SetThreadContext`로 RIP를 처리기로 돌리기. (b)와 (c)는 CPU 스레드가 호스트 코드 안(힙 잠금 등)에 있을 때 끼어들면 위험하므로, CPU마다 "지금 커널 코드에 있다" 표시를 두고 그때만 쓴다. (a)로 시작하고 지연을 잰다.
  5. **예외와 폴트:** uaccess가 호스트 폴트를 쓰지 않으므로(1절), 커널 ELF 안의 예외는 버그(`ud2`의 `BUG()`, 잘못된 포인터)뿐이다. `AddVectoredExceptionHandler`로 받아 `__bug_table`/oops로 넘긴다. VEH는 프레임 기반 처리기보다 먼저 불린다(문서 기억, 미확인). `KiUserExceptionDispatcher`가 `CONTEXT`(약 1.2 KiB)와 예외 레코드를 지금 스택에 쌓으므로 커널 스택에 그만큼 여유가 있어야 한다. ELF 코드에는 `.pdata`가 없어서 디버거가 커널 프레임을 풀지 못한다. `RtlAddFunctionTable`로 등록할지는 나중 일이다.
  6. **guard page:** 커널 스택은 Windows 스택이 아니므로 guard page가 없다. 커널의 `VMAP_STACK`과 같은 효과를 내려면 스택 아래 한 페이지를 `PAGE_NOACCESS`로 두고 VEH에서 스택 넘침으로 보고한다.
  7. **CET 그림자 스택:** `dsa-kernel.exe`가 CET 호환(`/CETCOMPAT`)으로 표시되면 스택 바꾸기(`__switch_to`)가 그림자 스택과 맞지 않아 끝난다(추론). 이 exe는 CET 호환 표시를 하지 않거나, 전환을 Windows fiber로 한다. 둘 중 무엇인지는 실험으로 정한다.
  8. **실행 메모리:** 적재기는 ELF의 텍스트를 `PAGE_EXECUTE_READ`로 둔다. 프로세스에 ACG(동적 코드 금지)를 걸면 안 된다. AppContainer(R106, INTENT D12)에서도 되는지는 재야 한다.
- 장점: 공통 커널 코드를 하나도 고치지 않는다. 같은 ELF 형식과 적재기를 macOS 호스트에서도 쓴다(Mach-O로 바꿀 필요가 없다). 커널의 도구(`objtool`, `kallsyms`, `scripts/`)가 그대로 돈다.
- 단점: 적재기와 트램펄린을 우리가 쓴다(작다). Windows 디버거와 프로파일러가 커널 심볼을 모른다.

**(나) clang `--target=x86_64-windows-gnu`/`-msvc`로 PE/COFF를 바로 만든다**

깨지는 것(공통 코드 기준, 추론과 확인을 섞음):

- **링커 스크립트:** `include/asm-generic/vmlinux.lds.h`와 `arch/*/kernel/vmlinux.lds.S`가 initcall 단계, `__ksymtab`, `__param`, `.data..percpu`, `__ex_table`, `__jump_table`, `.altinstructions`, `__bug_table`의 시작·끝 심볼을 만든다. `lld-link`는 링커 스크립트를 받지 않는다(LLD COFF 기억, 이 조사에서 문서를 다시 읽지 않았다). 남는 길은 MinGW의 GNU ld(PE 에뮬레이션에서 링커 스크립트를 받는다)이거나, MSVC CRT처럼 `$` 섹션 정렬(`.CRT$XCA`..`$XCZ`)로 시작·끝을 흉내 내는 것인데, 후자는 `include/linux/init.h`, `export.h`, `percpu-defs.h` 같은 공통 헤더를 고쳐야 한다. "`arch/`만 새로" 원칙과 어긋난다.
- **인라인 어셈블리:** 공통 헤더와 x86 헤더가 `.pushsection __jump_table, "aw"`, `@progbits`, `.type sym, @function`, `.size`를 쓴다. COFF 어셈블러는 `.def`/`.scl`/`.endef`와 다른 섹션 플래그 문법을 쓴다. static key, alternatives, `BUG()`, extable이 걸린다.
- **modpost:** ELF만 읽는다. LKL의 2015년 Windows 패치는 ELF가 아닐 때 `scripts/mod`를 짓지 않고 `scripts/link-vmlinux.sh`에서 modpost와 섹션 불일치 검사를 건너뛰게 했다(확인). 그 패치는 `pe-i386`(32비트)이었고, 기호 앞의 `_`(`HAVE_UNDERSCORE_SYMBOL_PREFIX`), `gnu_printf`, `stdarg.h` 우회를 더했으며, MinGW binutils에 weak 기호 패치가 있어야 했다(확인).
- **LLP64:** Windows 대상의 `long`은 32비트다. 커널은 `long`이 포인터 크기라는 가정을 곳곳에 한다. LKL은 64비트 Windows에서 이 문제 때문에 커널을 `x86_64-pc-cygwin-gcc`(PE/COFF를 내지만 LP64)로 짓고, 사용자 쪽만 MinGW로 지으며, NT weak external 패치 셋을 얹은 binutils 2.47을 직접 빌드한다(PR #630, 2026-12-03 병합, 확인). clang의 `-windows-gnu`/`-msvc`는 LLP64라 그대로는 안 된다(추론).
- **결론:** (나)는 공통 코드 수정, 별도 GCC 대상, 패치한 binutils를 요구한다. ACK을 따라갈 때마다 이 수정을 다시 맞춰야 한다.

**(다) 앞선 사례**

| 사례 | 무엇인가 | 가져올 방법 | 맞지 않는 것 | 라이선스 |
| --- | --- | --- | --- | --- |
| LKL (`github.com/lkl/linux`, `arch/lkl`) | 커널을 라이브러리로. Windows 호스트 지원(32비트는 2015년, 64비트는 PR #630, 2026-12-03 병합) | 호스트 연산 표 `struct lkl_host_operations`(`arch/lkl/include/uapi/asm/host_ops.h`: `print`, `panic`, `sem_*`, `mutex_*`, `thread_create`, `tls_*`, `mem_alloc`, `time`, `timer_set_oneshot`, `jmp_buf_set`, `jmp_buf_longjmp`, `mmap`/`munmap` 등)라는 좁은 경계의 모양. Windows에서 스택 사이를 뛸 때의 함정 | 커널 스레드마다 호스트 스레드를 두고 `__switch_to`가 세마포어로 넘긴다(`arch/lkl/kernel/threads.c`: `sem_up(next)`, `sem_down(prev)`). 전환마다 호스트 문맥 전환 두 번이다(R103의 이벤트 왕복 4.5 µs 수준으로 추론). Kconfig가 `!SMP`, `!SECCOMP`, `!COREDUMP`에 묶여 있다. 사용자 프로세스가 없다. 지금은 `CONFIG_MMU`("LKL MMU implementation") 선택이 있다. INTENT D1의 "MMU 없음"은 이제 정확하지 않지만 사용자 프로세스가 없다는 판단은 그대로다 | GPL-2.0 (커널 트리) |
| UML (`arch/um`, `arch/x86/um`) | 커널을 Linux 호스트의 프로세스로. 1절 | 구조 전체 | Linux 호스트 전용(ptrace, seccomp, `mmap` 파일, 시그널) | GPL-2.0 |
| UML의 옛 Windows/Cygwin 포트 | 있었다는 기록을 찾지 못했다. 확인하지 못함 | | | |
| coLinux | Windows 커널 드라이버로 Linux 커널을 ring 0에서 협력적으로 돌린다(32비트, 2011년 무렵 멈춤, 기억) | 없음 | 커널 드라이버를 요구한다. 사용자 모드가 아니다 | GPL-2.0 |
| WSL1 (`lxcore.sys`) | NT 커널 안에서 Linux 시스템 콜을 다시 구현 | fork를 NT 메모리 관리자의 COW로 한 생각(INTENT D1에 기록) | 진짜 커널이 아니다 | 비공개 |
| gVisor | Go로 다시 쓴 커널 | 시스템 콜을 가로채 다른 곳에서 처리하는 구조 | 진짜 커널이 아니다 | Apache-2.0 |
| Drawbridge, Graphene/Gramine | 라이브러리 OS와 좁은 PAL(호스트 추상 층, 수십 개 호출) | 호스트 쪽 표를 작게, 의미가 분명하게 정의하는 방법. 우리의 호스트 표는 이 생각을 따른다 | 커널이 아니라 라이브러리 OS | Drawbridge 비공개 연구, Gramine LGPL-3.0 |

**라이선스 표시(확인된 사실 + 결과):** UML과 LKL은 커널 트리의 GPL-2.0-only 파일이다. 그 코드를 우리 `arch/` 파일로 옮기거나 고쳐 쓰면 그 파일은 원저작자의 허락 없이 "OR Apache-2.0"을 붙일 수 없다. 그래서 (1) 우리 `arch/` 파일은 UML과 LKL의 방식을 읽고 처음부터 쓴다, (2) UML의 헤더나 `arch/x86`의 파일을 고치지 않고 `#include`로만 쓰는 것은 우리 파일의 라이선스를 바꾸지 않는다(결합물 전체는 GPL-2.0이다), (3) 브리프에 "UML, LKL 코드 복사 금지, 참고만"을 적는다. 또 (가)에서는 커널 ELF와 호스트 Rust 코드가 한 프로세스에서 서로 부르므로 INTENT D2가 말한 "커널 exe에 들어가는 우리 코드"에 호스트 표의 Rust 코드도 들어간다. 그 Rust 코드가 쓰는 크레이트는 MIT 등 GPL-2.0과 섞일 수 있는 쪽 라이선스로 받는다.

#### 4. arm64 호스트(Windows on ARM, macOS)에서 달라지는 것

이 절의 x86-64 전용 내용:

- 커널 ELF 자체(다시 지어야 한다. 같은 `arch/`의 하위 아키텍처로 arm64를 더한다).
- 호출 규약 바꾸기. Windows ARM64와 AAPCS64는 대부분 같지만 **x18**이 다르다: Windows ARM64에서 x18은 TEB를 가리키고, macOS에서는 플랫폼 예약이다. Linux arm64 커널은 shadow call stack에 x18을 쓴다. 우리 arm64 빌드는 `-ffixed-x18`로 x18을 건드리지 않고 SCS를 끈다(추론).
- `%gs`와 TEB, `TlsSlots` 오프셋, `ms_abi`(arm64에는 없다), `sysv64`.
- red zone(macOS arm64 ABI에는 128바이트 red zone이 있다. 커널 코드는 쓰지 않으니 경계에서만 본다).
- CET 대신 arm64는 PAC/BTI. macOS의 실행 메모리는 `MAP_JIT`와 hardened runtime 권한(`com.apple.security.cs.allow-jit` 또는 `allow-unsigned-executable-memory`)이 있어야 ELF 텍스트를 올릴 수 있다(추론).
- `dsx_syscall::x86_64`의 고정 페이지 표와 `hlt; sysretq` 목적지, XSAVE 형식(`extended.rs`).
- UML 쪽 사실(시그널, ptrace)은 호스트 OS 차이이지 CPU 차이가 아니다.

### 근거 링크와 버전

- UML 함수 이름: `https://raw.githubusercontent.com/torvalds/linux/v6.12/arch/um/...`(`kernel/tlb.c`, `os-Linux/skas/process.c`, `os-Linux/skas/mem.c`, `kernel/skas/mmu.c`, `kernel/process.c`, `kernel/skas/process.c`, `kernel/um_arch.c`, `kernel/physmem.c`, `os-Linux/mem.c`, `kernel/time.c`, `os-Linux/time.c`, `kernel/irq.c`, `os-Linux/signal.c`, `kernel/skas/syscall.c`, `kernel/skas/uaccess.c`), `arch/x86/um/signal.c`. 2026-12-14에 읽음.
- UML seccomp 모드: v6.18의 `arch/um/os-Linux/skas/process.c`(`wait_stub_done_seccomp`, `using_seccomp`), `arch/um/kernel/skas/stub_exe.c`. 6.16-rc1 병합(`https://lists.infradead.org/pipermail/linux-um/2024-October/008229.html`의 RFC, 6.13에는 넣지 않는다고 적음).
- UML SMP: `https://lwn.net/Articles/1043532/`(v4 커버 레터, 2025-10), `https://lkml.iu.edu/hypermail/linux/kernel/2512.0/05970.html`(`[GIT PULL] uml 6.19-rc1`), `https://kernelnewbies.org/Linux_6.19`(2026-02-08 릴리스), 6.18과 6.19의 `arch/um/os-Linux/` 목록 비교(GitHub API).
- LKL: `https://github.com/lkl/linux`(master, `arch/lkl/kernel/threads.c`, `arch/lkl/include/uapi/asm/host_ops.h`, `arch/lkl/Kconfig`), 2015년 Windows 패치 `https://lkml.iu.edu/hypermail/linux/kernel/1511.0/01878.html`, Win64 `https://github.com/lkl/linux/pull/630`(2026-12-03 병합).
- ACK: `https://source.android.com/docs/core/architecture/kernel/android-common`, `https://source.android.com/docs/core/architecture/kernel/gki-android17-6_18-release-builds`.
- 이 저장소: `dsx/syscall/{compartment,channel,stop,extended,x86_64}.rs`, `dsx/memory/{pool,space,changes,peer}.rs`, `dsx/memory/pool.mingw.rs`, `dsx/syscall/channel.mingw.rs`, `dsx/process/{guest,kernel}.rs`, RESEARCH R103, R106, PROJECT B행.

### 권고

**빌드 방법:** (가). ACK android17-6.18을 고정하고, `dsx/kernel/linux/`에 `arch/<이름>/`(C와 어셈블리, 첫 줄 `SPDX-License-Identifier: GPL-2.0-only OR Apache-2.0`)과 받아 오기·빌드 스크립트를 둔다. 커널은 CI의 Linux에서 `LLVM=1`로 ELF를 짓고, `dsa-kernel.exe`(Rust)가 그것을 올린다. 호스트 표는 한 헤더(`arch/<이름>/include/asm/host.h`)에 `ms_abi` 함수 포인터로 정의하고, Rust 쪽의 같은 표는 `dsx/kernel/`의 플랫폼 파일(`host.mingw.rs`)이 채운다.

**B3 안의 첫 이정표(이 순서):**

1. **K0 뼈대 빌드:** 빈 `arch/`(Kconfig, Makefile, `vmlinux.lds.S`, 최소 `asm/` 헤더, 나머지는 `asm-generic`)로 `tinyconfig`에 가까운 설정이 링크된다. 통과: CI에서 ELF가 나오고, `readelf`로 진입점과 재배치 종류를 확인한다.
2. **K1 적재와 첫 출력:** `dsa-kernel.exe`가 ELF를 올리고 호스트 표를 넘겨 진입점을 부른다. `start_kernel()` 전에 `host->print`로 한 줄을 낸다. VEH가 `ud2`를 받아 보고한다.
3. **K2 `start_kernel()` 끝까지(단일 CPU):** 풀을 물리 메모리로(`setup_physmem` 자리), 스택 바꾸기 `__switch_to`, 커널 스레드, clockevent와 clocksource, idle, 걸린 인터럽트 처리. 통과: "No working init found"로 panic한다.
4. **K3 `/init` 실행(단일 CPU):** initramfs(`CONFIG_INITRAMFS_SOURCE`)에 정적 x86-64 `/init` 하나. `kernel_execve` → `start_thread` → `init_new_context`에서 `Guest::start`, 페이지 표 변경을 `Change`로, 사용자 실행 고리(`Channel::next`/`reply`), 폴트(A/D 흉내), `write(1)`이 호스트 로그에 닿는다. 이것으로 PROJECT의 통과 조건("`dsa-kernel.exe`가 VM 없이 커널을 시작해 `/init`을 실행한다")에 닿는다.
5. **K4 SMP:** CPU 수를 호스트 논리 프로세서 수로. CPU마다 호스트 스레드, IPI, CPU마다 타이머, `Guest::stop`으로 사용자 모드 선점. 통과: `/init`이 CPU 수만큼 스레드를 돌려 모두 동시에 돈다. B3의 "SMP"를 여기서 채운다.
6. **K5 메모리 돌려주기:** 버디 할당기가 놓은 페이지를 호스트에 돌려준다(아래 3번 실험의 결과로).

K0~K1은 B1, B2와 상관없이 바로 할 수 있다. K3부터 B1(격리 칸)과 B2(주소 공간)를 쓴다.

**검증한 것과 추론한 것:** UML·LKL의 파일과 함수 이름, UML SMP와 seccomp 모드의 병합 판, LKL Windows 빌드의 도구와 제약, ACK 분기는 소스로 확인했다. 호출 규약 처리, 스택 트램펄린, VEH, CET, TLS, 인터럽트 끊기 방법, PE 빌드에서 깨지는 공통 헤더 목록, Windows API 이름은 기억과 추론이고 아래 실험으로 확인한다.

### 모르는 것 (위험 순서, 각각 가장 작은 실험)

1. **돌고 있는 커널 코드에 인터럽트를 넣는 방법과 그 지연.** 허용 지점에서만 처리하면 타이머가 얼마나 늦는지, special user APC나 `SetThreadContext`가 안전하게 끼어드는지. 실험: 작은 Rust exe가 자기가 할당한 스택에서 빈 루프를 돌리는 스레드에 (a) 플래그, (b) `QueueUserAPC2` special APC, (c) `SuspendThread`+`SetThreadContext`로 끼어들고 지연 분포를 잰다. 스레드가 `HeapAlloc` 안에 있을 때 끼어들어도 교착이 없는지 본다. 기계: 이 PC(Windows 11 빌드 26300), 실행은 디스패치하는 세션이 한다.
2. **Windows 프로세스 안에서 ELF 코드를 남의 스택으로 돌리기.** `ms_abi` 표, 스택 트램펄린, VEH가 커널 스택 위의 `ud2`를 받는지, `CONTEXT`를 쌓을 여유, CET가 켜진 exe에서 스택 바꾸기가 끝나는지. 실험: clang으로 지은 200줄짜리 freestanding static-PIE ELF(두 스택 사이를 오가는 `switch_to`, 호스트 표 호출, `ud2`)와 그것을 올리는 Rust 적재기. 기계: ELF는 CI 또는 WSL, 실행은 이 PC. 이 PC에 clang이 있는지는 확인할 것.
3. **풀의 페이지를 호스트에 돌려주기.** `SEC_RESERVE` 섹션의 뷰에서 `DiscardVirtualMemory`, `VirtualAlloc(MEM_RESET)`, `OfferVirtualMemory`가 실제 RAM과 commit을 줄이는지, 다른 프로세스와 WHP 파티션의 매핑에 무엇이 보이는지. 실험: `dsx_memory::Pool`에 256 MiB를 commit하고 쓴 뒤 각 호출로 놓고 작업 집합과 commit 양을 잰다. 기계: 이 PC. 메모리 목표(INTENT D1의 100 MiB)에 바로 걸린다.
4. **사용자 모드 선점의 비용.** `Guest::stop` → `Request::Stopped` 왕복 시간과, 틱마다 선점할 때의 부하. 실험: 기존 `dsx/process` 시험 틀에 시간 재기를 더한다. 기계: 이 PC.
5. **`exec`에서 같은 호스트 프로세스가 격리 칸을 새로 만들 수 있는지.** R103은 동시에 둘이 안 된다는 것만 쟀다. 실험: 파티션을 만들고 `WHvDeletePartition`한 뒤 다시 만들어 매핑과 실행이 되는지. 기계: 이 PC. 안 되면 `exec`마다 호스트 프로세스를 새로 띄운다(D25의 앱별 실행 파일과도 엮인다).
6. **ACK 설정을 새 아키텍처로 맞추기.** GKI의 `gki_defconfig`는 x86_64와 arm64 전용이다. Android가 요구하는 설정(binder, binderfs, SELinux, cgroup, `android-base.config`)이 우리 `arch/`에서 모두 켜지는지, 어떤 x86 전용 선택(예: `X86_*`, KVM, 특정 드라이버)을 빼야 하는지. 실험: K0 뒤 `olddefconfig` 결과와 Android 요구 목록을 비교하는 스크립트. 기계: CI.
7. **`current`와 CPU 번호를 어디서 읽을지.** TEB `TlsSlots`를 ELF 코드에서 직접 읽는 방법의 오프셋과 비용, 또는 `thread_info`를 스택 맨 아래에 두는 옛 방식. 실험: 2번 실험에 함께 넣는다.
8. **CPU 스레드가 채널과 인터럽트를 같이 기다리는 비용.** 지금 채널은 이벤트 하나를 기다린다. `WaitForMultipleObjects`로 바꿀 때 R103의 0.28 µs(깨어 있을 때)와 잠들 때 값이 얼마나 바뀌는지. 실험: `dsx/syscall/examples/cost.rs`에 두 번째 이벤트를 더해 잰다. 기계: 이 PC.
9. **`dsa-kernel.exe`에 들어가는 크레이트의 라이선스.** Apache-2.0만 주는 크레이트가 하나라도 있으면 GPL-2.0-only 커널과 한 실행 파일로 묶을 수 없다는 판단이 맞는지, 그리고 지금 `dsx` 크레이트들의 의존 목록. 실험: `cargo metadata`의 라이선스 필드를 훑는 스크립트(빌드 없음). 법적 판단은 소유자 몫이다.
10. **android17-6.18 커널이 Android 16 사용자 영역을 돌리는지.** 커널과 플랫폼의 호환 표를 다시 확인할 것. 기계: 문서.
11. **낮은 권한 토큰에서 실행 메모리 올리기.** R106의 낮은 무결성 수준 토큰으로 띄운 `dsa-kernel.exe`가 ELF 텍스트를 `PAGE_EXECUTE_READ`로 둘 수 있는지. 실험: R106의 프로그램에 `VirtualProtect` 한 줄을 더한다. 기계: 이 PC.
12. **UML의 옛 Windows 포트와 UML의 nommu 작업**은 이번 조사에서 확인하지 못했다. 결정에는 영향이 없다고 본다.

## R108. 풀의 페이지를 호스트에 돌려줄 수 있는가 (2026-12-14)

질문: 풀(`dsx_memory::Pool`)은 페이징 파일로 받치는 섹션 하나(`SEC_RESERVE`)이고, 지금은 페이지를 커밋하기만 한다. 커널이 놓은 페이지의 RAM을 호스트에 돌려줄 호출이 있는가. R107의 "모르는 것" 3이다.

답: **`DiscardVirtualMemory`로 RAM은 돌아온다. 다만 그 페이지를 붙인 모든 뷰가 버려야 돌아오고, 커밋 양은 섹션을 닫을 때까지 돌아오지 않는다.** 격리 칸(WHP 파티션)에 붙은 페이지가 어떻게 되는지는 재지 않았다.

### 측정

- **환경:** 소유자 PC(Windows 11 Pro 빌드 26300). 다른 프로그램이 돌고 있어 시스템의 사용 가능 메모리는 가만히 있어도 수십 MiB씩 움직였다.
- **방법:** 512 MiB 섹션을 `SEC_RESERVE`로 만들고 한 프로세스에서 뷰 둘(가, 나)을 연다. 뷰 가로 256 MiB를 커밋해 페이지마다 7을 쓰고, 뷰 나로 모두 읽는다. 그다음 호출 하나를 하고 프로세스의 작업 집합, 시스템 커밋 양, 사용 가능 메모리를 읽고, 뷰 나의 페이지가 작업 집합에 남았는지 `QueryWorkingSetEx`로 센 뒤, 뷰 나로 다시 읽어 내용을 본다.

| 호출 | 결과 | 작업 집합 (516 MiB에서) | 사용 가능 메모리 | 뷰 나로 다시 읽은 값 |
| --- | --- | --- | --- | --- |
| `VirtualFree(MEM_DECOMMIT)` | 실패(오류 87) | 그대로 | 그대로 | 7 |
| `DiscardVirtualMemory`, 뷰 가만 | 성공 | 260 MiB | 그대로 | 0 |
| `DiscardVirtualMemory`, 두 뷰 모두 | 성공 | 4 MiB | 약 240 MiB 늘어남 | 0 |
| `VirtualAlloc(MEM_RESET)` | 성공 | 그대로 | 그대로 | 7 |
| `OfferVirtualMemory` | 성공 | 260 MiB | 그대로 | 7 |
| `EmptyWorkingSet` | 성공 | 0 MiB | 2초 뒤 약 260 MiB 늘어남 | 7 |

- **커밋 양:** 어느 호출 뒤에도 시스템 커밋 양은 줄지 않았다. 섹션을 닫을 때 약 260 MiB가 줄었다.
- **`DiscardVirtualMemory`:** 내용이 버려진다(다른 뷰로 읽으면 0이다). 한 뷰만 버리면 다른 뷰의 작업 집합에 페이지가 남아 RAM은 돌아오지 않는다. 두 뷰가 모두 버리면 돌아온다. 그 뒤에 읽으면 0으로 채운 새 페이지가 붙는다.
- **`MEM_RESET`과 `OfferVirtualMemory`:** 성공을 돌려주지만 내용이 남고 RAM은 돌아오지 않았다. 섹션의 뷰에는 듣지 않는 것으로 보인다.
- **`EmptyWorkingSet`:** 내용이 남는다. 페이지를 페이징 파일로 밀어낼 뿐이라 돌려주는 것이 아니다.

### 설계에 주는 뜻

- 커널이 페이지를 놓으면 커널 프로세스가 자기 뷰에서 `DiscardVirtualMemory`를 부른다. 그 페이지를 아직 붙이고 있는 게스트 프로세스가 있으면 RAM은 남으므로, 놓기 전에 모든 주소 공간에서 떼어져 있어야 한다. 커널은 페이지를 놓기 전에 매핑을 없애므로 순서는 맞는다.
- 게스트 프로세스는 풀 전체를 뷰로 열고 있다. 격리 칸에서 뗀 페이지도 그 프로세스의 뷰에서 닿은 적이 있으면 작업 집합에 남는다. 게스트 프로세스가 자기 뷰를 거쳐 페이지에 닿는 일이 있는지(지금 코드는 격리 칸에 붙이기만 한다)와, 파티션에 붙은 페이지가 뷰의 작업 집합과 따로 세어지는지는 재야 한다.
- 커밋 양은 풀이 가장 컸을 때의 크기로 남는다. RAM이 아니라 페이징 파일 한도에 드는 양이다. 줄이려면 풀을 섹션 여럿으로 나눠 빈 섹션을 닫는 길이 있으나, 필요한지는 쉴 때의 커밋 양을 잰 뒤 정한다.

### 재지 않은 것

- 격리 칸(`WHvMapGpaRange`)에 붙은 페이지에 대한 `DiscardVirtualMemory`의 효과, 뗀 뒤의 효과.
- 서로 다른 프로세스의 뷰(이 측정은 한 프로세스의 뷰 둘이다).
- 호출의 비용(페이지마다, 범위마다).

## R109. 뗀 페이지가 나중에 만든 가상 프로세서에 남는 경우 (2026-12-14)

질문: `fr48_a_write_to_a_shared_page_lands_in_a_private_copy`가 GitHub의 Windows Server 2025 러너에서만 실패한다. 격리 칸에서 뗀(`WHvUnmapGpaRange`) 페이지를 코드가 여전히 읽고 쓴다. 어느 조건에서 그런가.

답: **뗀 뒤에 어떤 가상 프로세서도 돌지 않은 채로 새 가상 프로세서를 만들면, 그 프로세서가 뗀 페이지에 닿는다. 원인은 모른다.** 이 PC에서는 어느 경우에도 일어나지 않는다.

- **환경:** 러너는 `windows-latest`(Windows Server 2025, 이미지 `windows-2025-vs2026`)로, 그 자체가 가상 머신이다. 이 PC는 Windows 11 Pro 빌드 26300이다. 코드는 develop의 커밋 `d710618e7`, 실행 49189026249.
- **방법:** 시험이 실패하면 경우마다 새 격리 칸을 만들어 같은 코드(페이지를 읽고, 1을 더해 쓰고, `syscall`)를 돌리고, 뗀 뒤의 실행이 무엇으로 나오는지 찍는다. "폴트"가 옳은 결과다.

| 경우 (쓰기 가능 페이지, 첫 프로세서가 닿은 뒤에 뗌) | 러너 | 이 PC |
| --- | --- | --- |
| 뗀 뒤에 만든 다른 프로세서가 읽음 | **닿음** | 폴트 |
| 같은 번호의 프로세서를 지우고 다시 만들어 읽음 | 폴트 | 폴트 |
| 아무 프로세서도 닿지 않은 페이지 | 폴트 | 폴트 |
| 읽는 프로세서를 닿기 전에 만들어 둠 | 폴트 | 폴트 |
| 뗀 뒤 첫 프로세서를 한 번 더 돌리고, 그다음 새 프로세서 | 폴트 (둘 다) | 폴트 |
| 두 번 뗌 (두 번째도 성공을 돌려줌) | **닿음** | 폴트 |
| 뗀 뒤 다른 주소에 다른 페이지를 붙였다 뗌 | **닿음** | 폴트 |
| 읽기 전용으로 붙여 읽은 뒤 뗌 | 쓰기 폴트 (읽기는 닿음) | 폴트 |
| 읽기 전용으로 읽은 뒤 사본으로 바꾸고 뗌 | **닿음** | 폴트 |

- **읽는 법:** 러너에서는 떼는 일이 "그때 있는 프로세서가 다음에 돌 때"에야 끝나는 것처럼 보이고, 그 사이에 만든 프로세서는 떼기 전의 표를 받는다. 한 번 더 떼거나 다른 붙이기를 해도 달라지지 않는다. 이것은 관찰이지 원인이 아니다. 러너가 가상 머신 안이라(중첩 가상화) 그런지, Windows Server 2025 계열의 하이퍼바이저가 그런지는 가르지 못했다.
- **무게:** 격리 칸의 경계(FR-52)에 닿는다. 커널이 거둔 페이지에 새 스레드가 닿으면, 그 풀 페이지를 다음에 받은 쪽의 내용이 보인다.
- **재지 않은 것:** 가상 머신이 아닌 Windows 11 24H2와 Windows Server 2025. 뗀 뒤 새 프로세서를 만들기 전에 있는 프로세서를 깨워(`WHvCancelRunVirtualProcessor`) 한 번 나오게 하는 것으로 막아지는지. 프로세서를 미리 만들어 두는 비용.
- **대책 후보(정하지 않음):** 프로세서를 닿기 전에 만들어 두면 폴트가 난다. 게스트 스레드가 생길 때마다 프로세서를 만드는 지금 코드를, 프로세서를 몇 개씩 미리 만들어 두고 나눠 주는 것으로 바꾸는 길이 있다. 답은 R178에 있다.

## R110. 커널 코드를 남의 스택에서 돌리고 밖에서 인터럽트를 넣을 수 있는가 (2026-12-14)

질문: R107이 가장 위험하다고 꼽은 둘. System V 규약으로 지은 코드가 Windows 스레드에서, 그 스레드의 것이 아닌 스택으로 돌 수 있는가(폴트를 받고, Windows를 부르면서). 그리고 돌고 있는 그 코드에 다른 스레드가 인터럽트를 끼워 넣을 수 있는가.

답: **이 PC에서는 둘 다 된다.** 남의 스택에서 폴트 64번을 벡터 예외 처리기가 받아 페이지를 채워 주고 코드가 이어졌고, 그 스택에서 Windows 호출도 됐다. 밖에서 넣은 인터럽트 2만 번이 모두 들어갔고 코드는 값을 잃지 않았다. 한 번에 약 23 µs다.

- **환경:** Windows 11 Pro 빌드 26300, x86-64, Rust 1.99.1의 릴리스 빌드(`extern "sysv64"` 함수, `global_asm!`). 프로세스의 사용자 그림자 스택(CET)은 꺼져 있다(`ProcessUserShadowStackPolicy`의 켜짐 비트 0).
- **방법:** `VirtualAlloc`으로 잡은 1 MiB를 스택으로 삼아 `rsp`를 바꾸고 System V 함수를 부른다. 그 함수는 (1) 예약만 한 64쪽에 쓰고 읽는다(쪽마다 접근 위반, 벡터 예외 처리기가 그 쪽을 commit하고 이어 돌린다), (2) 그 스택에서 `GetCurrentThreadId`, `Sleep`, `CreateEventW`, `WaitForSingleObject`를 바로 부른다, (3) 멈추라고 할 때까지 돈다. 그동안 다른 스레드가 `SuspendThread`, `GetThreadContext`, 스택에 돌아갈 주소를 쓰고 `Rip`를 처리기로 바꾸는 `SetThreadContext`, `ResumeThread`를 2만 번 한다. 처리기는 플래그를 지키고 횟수를 하나 올린 뒤 `ret 128`로 끊긴 자리에 돌아간다(끊긴 `rsp` 아래 128바이트는 건드리지 않는다).

| 잰 것 | 결과 |
| --- | --- |
| 남의 스택에서 난 폴트 | 64번 모두 처리기가 받음. 폴트 때의 `rsp`는 그 스택 안 |
| 폴트 뒤의 값 | 합 2080 (기대 2080) |
| 남의 스택에서 Windows 호출 | 넷 모두 정상 (`WaitForSingleObject`는 시간 초과 `0x102`) |
| 넣은 인터럽트 | 20000번 요청, 거부 0, 처리 20000 |
| 한 번의 비용(멈춤, 읽기, 쓰기, 다시 돌림) | 23.4 µs |

- **읽는 법:** 벡터 예외 처리기는 스레드의 스택 범위(TEB)를 보지 않고 불린다. 커널의 폴트(쓸 때 복사, 요구 페이징)를 이 길로 받을 수 있다. 인터럽트를 넣는 값 23 µs는 타이머 틱(초당 수백 번)에는 넉넉하고, 초당 수만 번 오는 것(네트워크 입출력)에는 비싸다. 그런 것은 R107이 적은 대로 "걸린 인터럽트 비트"를 코드가 스스로 보는 길로 받아야 한다.
- **재지 않은 것:**
  - 그림자 스택(CET)이 켜진 프로세스. `ret`으로 돌아가는 이 방식과 스택 바꾸기는 그림자 스택과 맞지 않을 수 있다. 커널 exe를 CET 호환으로 표시하지 않으면 켜지지 않지만, 조직 정책으로 강제될 때는 모른다.
  - 스레드가 Windows 호출 안에서 멈춘 경우. 이 측정의 스레드는 늘 자기 코드 안에 있었다. 진짜 커널은 호스트 호출 중일 수 있고, 그때는 `Rip`를 바꾸면 안 되므로 호출이 끝날 때 보도록 미뤄야 한다.
  - 프레임 기반 처리기(SEH)와 스택 풀기. 커널 코드는 쓰지 않지만, 그 스택에서 부른 Windows 함수가 예외를 던지면 어떻게 되는지는 보지 않았다.
  - 확장 상태(SSE, AVX)를 쓰는 처리기. 이 처리기는 레지스터를 건드리지 않는다.
  - Arm64.

## R111. 요청과 인터럽트를 함께 기다리는 값 (2026-12-14)

질문: R107의 여덟째. 커널의 CPU 스레드는 게스트 스레드의 요청(채널)과 자기에게 온 인터럽트를 함께 기다려야 한다. 기다리는 것이 하나에서 둘이 되면 왕복이 얼마나 비싸지는가.

답: **잴 수 있는 차이가 없다. 잠든 스레드를 깨우는 값(왕복 8~20 µs)이 전부를 덮는다.**

- **환경:** Windows 11 Pro 빌드 26300, x86-64, 릴리스 빌드. PC에서 다른 작업(에이전트의 컴파일 검사)이 돌고 있었다.
- **방법:** 한 프로세스의 두 스레드가 이벤트로 서로를 깨우고 기다리기를 10만~20만 번 한다. 기다림을 `WaitForSingleObject`(하나), `WaitForMultipleObjects`(둘, 넷: 나머지는 끝내 울리지 않는 이벤트)로 바꿔 가며 왕복 하나의 시간을 본다. 울리는 이벤트를 목록의 처음과 끝에 둔 것도 따로 본다.

| 기다리는 것 | 코어에 묶지 않음 (세 번) | 코어 둘에 묶음 (7번 중 최소, 두 번) |
| --- | --- | --- |
| 하나 | 7.8, 12.1, 13.8 µs | 15.8, 15.4 µs |
| 둘, 울리는 것이 처음 | 9.2, 12.5, 16.5 µs | 20.2, 18.2 µs |
| 둘, 울리는 것이 끝 | 12.0, 16.5, 18.2 µs | 19.2, 15.1 µs |
| 넷, 울리는 것이 끝 | 9.6, 14.0, 20.9 µs | 20.8, 15.8 µs |

- **읽는 법:** 값이 실행마다 두 배씩 흔들리고, 하나와 넷의 순서가 실행마다 뒤바뀐다. 핸들을 더 기다리는 값은 이 흔들림(수 µs)보다 작다. 그러니 인터럽트용 이벤트를 채널의 이벤트와 함께 기다리게 해도 된다. 정말 아껴야 하는 것은 잠들었다 깨는 값이고, 채널은 이미 20 µs를 돌며 기다려 그것을 피한다(`Channel::SPIN`). 인터럽트도 같은 식으로 받는다: 걸린 인터럽트를 공유 메모리의 비트로 두어 도는 동안 보고, 잠들 때만 이벤트를 함께 기다린다.
- **재지 않은 것:** 조용한 PC에서의 값. 서로 다른 프로세스 사이(채널의 실제 모양; R103의 채널 측정이 그쪽이다). 수 µs보다 작은 차이.

## R112. 커널 메모리의 한 쪽을 다른 주소에 한 번 더 붙이기 (2026-12-15)

질문: 호스트 프로세스로 도는 커널이 `vmalloc`을 쓰려면, 커널의 물리 메모리 한 쪽을 커널이 고른 다른 주소(`vmalloc` 범위)에서도 보이게 해야 한다. 커널 코드가 호스트 프로세스의 코드로 그 주소를 직접 읽고 쓰기 때문이다. Windows에서 4 KiB 한 쪽 단위로 그렇게 할 수 있는가, 값은 얼마인가.

답: **된다. 한 쪽을 붙이는 데 약 3.8 µs, 떼는 데 약 2.4 µs다.** 메모리를 섹션으로 만들고, `vmalloc` 범위를 placeholder로 잡아 한 쪽씩 쪼개어 섹션의 그 쪽을 보는 view로 바꾼다.

- **언제 드러났나:** 콘솔 터미널을 넣자(`CONFIG_TTY`, PR 1582) 커널이 시작 중에 멈췄다. `n_tty_open`이 `vzalloc`으로 받은 주소에 쓰다가 폴트가 났다(실행 49338634597). 그때까지 `vmalloc`을 쓰는 코드가 없었다. 콘솔은 PR 1583으로 되돌렸다.
- **환경:** Windows 11 Pro 빌드 26300, x86-64, Rust 릴리스 빌드, `windows-sys` 0.61. 조용하지 않은 PC에서 한 번 잰 값이다.
- **방법:** `CreateFileMappingW`로 페이지 파일에 놓인 64 MiB 섹션을 만들고 전체를 실행과 쓰기가 되는 view 하나로 붙인다(커널의 물리 메모리 구실). `VirtualAlloc2`(`MEM_RESERVE_PLACEHOLDER`)로 1 GiB를 잡는다. 한 쪽을 `VirtualFree`(`MEM_PRESERVE_PLACEHOLDER`)로 쪼개고, `MapViewOfFile3`(`MEM_REPLACE_PLACEHOLDER`)로 섹션의 임의의 쪽을 그 자리에 붙인다. 뗄 때는 `UnmapViewOfFile2`(`MEM_PRESERVE_PLACEHOLDER`)다.

| 잰 것 | 결과 |
| --- | --- |
| 64 KiB의 배수가 아닌 주소에, 섹션의 64 KiB 배수가 아닌 쪽을 붙이기 | 된다 |
| 전체 view로 쓴 값을 붙인 쪽에서 읽기, 그 반대 | 둘 다 같은 값 |
| 이웃한 세 쪽에 섹션의 서로 떨어진 쪽(900, 5, 17)을 붙이기 | 된다 |
| 읽기 전용으로 붙이기 | 된다 |
| 뗀 자리에 다른 쪽을 다시 붙이기 | 된다 |
| 2만 쪽을 하나씩 붙이기 | 쪽마다 3.77 µs |
| 붙인 쪽에 처음 닿기 | 쪽마다 1.79 µs |
| 2만 쪽을 하나씩 떼기 | 쪽마다 2.35 µs |

- **읽는 법:** `vmalloc`은 커널이 드물게 부르는 길이다(큰 표, 모듈, 스택 일부). 쪽마다 수 µs는 받아들일 만하다. 쪽마다 view가 하나씩 생기므로 `vmalloc`을 수십만 쪽 쓰는 커널에서는 view의 수를 다시 봐야 한다.
- **설계에 주는 것:** (1) Windows에서 커널의 메모리는 `VirtualAlloc`이 아니라 섹션의 view여야 한다(`dsx/kernel/room.mingw.rs`). (2) 커널 쪽에서는 `vmalloc`이 쪽 표를 바꾼 뒤 부르는 `flush_cache_vmap`과 뗀 뒤 부르는 `flush_tlb_kernel_range`가 호스트에 "이 범위를 표대로 맞춰라"를 말하는 자리다. 게스트 프로세스의 주소 공간을 맞추는 지금 방식(`hosted_space_sync`)과 같은 모양이다. (3) Linux 호스트는 `memfd`와 `mmap(MAP_FIXED)`, macOS는 `mach_vm_remap`이 같은 일을 한다(재지 않음).
- **재지 않은 것:** 여러 쪽을 한 view로 붙이는 값(프로브의 그 부분은 placeholder를 다시 합치는 데서 실패했다, 오류 487). 섹션 view로 바꾼 뒤 격리 칸에 붙이는 값(`WHvMapGpaRange`)이 달라지는지. Linux와 macOS 호스트. 러너(가상 머신 안)에서의 동작.

## R113. 격리 칸 안의 코드가 `cpuid`로 보는 값 (2026-12-15)

질문: 앱의 코드는 WHP 격리 칸 안에서 고치지 않은 채 돈다. 그 코드가 `cpuid`를 부르면 호스트 프로세서의 값을 보는가, WHP가 만든 값을 보는가.

답: **WHP가 만든 값을 본다.** 이름과 제조사, 확장 상태의 크기는 호스트와 같다. 그러나 가장 큰 leaf 번호, 논리 프로세서 수와 APIC id, 기능 비트 여러 개, 전원 관리(leaf 6), 토폴로지(leaf 0xB)가 호스트와 다르다. 하이퍼바이저 비트(leaf 1 `ecx` 31번)는 켜지지 않고, `0x40000000`도 0이다. 격리 칸은 지금 CPUID 결과를 하나도 정하지 않는다(`dsx/syscall/compartment.mingw.rs`).

- **환경:** Windows 11 Pro 빌드 26300, Intel Core(family 6, model 0xAA, stepping 4). develop 4aa35b22e.
- **방법:** `dsx-syscall`의 격리 칸 시험 도우미로 칸을 만들고, leaf마다 `mov eax, leaf; mov ecx, subleaf; cpuid; mov r8d, ecx; syscall`을 돌렸다. `syscall`은 `rcx`를 덮으므로 `ecx`는 `r8`로 옮겨 읽었다. 같은 스레드에서 호스트의 `__cpuid_count` 값을 나란히 적었다. 프로브는 커밋하지 않았다.

| leaf | 격리 칸 (eax ebx ecx edx) | 호스트 (eax ebx ecx edx) | 다른 점 |
| --- | --- | --- | --- |
| 0 | 0000001c 756e6547 6c65746e 49656e69 | 00000023 756e6547 6c65746e 49656e69 | 가장 큰 leaf가 0x1c와 0x23 |
| 1 | 000a06a4 00000800 7eda3203 0f8bfbff | 000a06a4 28800800 fffaf38b bfcbfbff | 논리 프로세서 수와 APIC id가 0, `ecx`와 `edx`의 기능 비트 여러 개가 꺼짐 |
| 6 | 00000000 00000000 00000001 00000000 | 009f8ff3 00000002 00000409 00060003 | 전원 관리 정보가 없음 |
| 7.0 | 00000001 219c27ab 184007a4 20104410 | 00000002 239c27a9 184007a4 bc18c410 | `ebx`, `edx`의 비트 일부가 다름 |
| 0xB.0 | 00000000 00000000 00000000 00000000 | 00000001 00000002 00000100 00000028 | 토폴로지가 없음 |
| 0xB.1 | 00000000 00000000 00000000 00000000 | 00000007 00000016 00000201 00000028 | 토폴로지가 없음 |
| 0xD.0 | 00000007 00000340 00000340 00000000 | 00000007 00000340 00000340 00000000 | 같음 |
| 0x40000000 | 00000000 00000000 00000000 00000000 | 4000000c 7263694d 666f736f 76482074 | 호스트는 루트 파티션이라 하이퍼바이저 leaf가 있음 |
| 0x80000001 | 00000000 00000000 00000121 2c100800 | 00000000 00000000 00000121 2c100800 | 같음 |
| 0x80000002 | 65746e49 2952286c 726f4320 4d542865 | 65746e49 2952286c 726f4320 4d542865 | 같음(이름) |

- **읽는 법:** 앱이 보는 프로세서는 호스트의 것이 아니라 WHP가 줄인 것이다. 프로세서 수와 토폴로지가 0이라, 그 값으로 스레드 수를 정하는 코드는 호스트와 다르게 움직인다. 반대로 호스트에는 있지만 칸에서 꺼진 비트가 있으므로, 호스트 값을 그대로 돌려주려면 그 기능이 칸 안에서 실제로 되는지 비트마다 따져야 한다.
- **설계에 주는 것:** 고르는 길은 둘이다. WHP의 CPUID 결과 목록(`WHvPartitionPropertyCodeCpuidResultList`)으로 칸을 만들 때 값을 정하면 실행 중 비용이 없지만, 프로세서마다 다른 값(APIC id)은 하나로 고정된다. CPUID 나옴(`WHvPartitionPropertyCodeCpuidExitList`, `WHvRunVpExitReasonX64Cpuid`)으로 받으면 그 스레드가 지금 도는 호스트 프로세서의 값을 줄 수 있지만, `cpuid`마다 칸을 나온다. 어느 쪽으로, 어디까지 호스트 값과 맞출지는 요구 사항이 아직 없어 정하지 않았다.
- **재지 않은 것:** leaf 0x1F, 0x14(Intel PT), 0x80000008 이후. `/proc/cpuinfo`(`arch/hosted`에는 아직 없다).

## R114. 새 커널에서 시스템 콜, 쪽, 프로세스, binder 하나의 값 (2026-12-15)

질문: 진짜 커널이 게스트 프로세스를 돌릴 때 시스템 콜, 쪽 하나, `fork`, `exec`, binder 왕복은 얼마나 드는가. PROJECT B4의 통과 조건과 SPEC FR-48의 수용 기준이 요구하는 값이다.

- **환경:** Windows 11 Pro 빌드 26300, Intel Core Ultra 7 155H(논리 프로세서 22개), release 빌드, 조용하지 않은 PC. 커널은 CI 실행 49515216434와 49518023962가 빌드한 것이다.
- **방법:** 시험용 첫 프로그램(`dsx/kernel/linux/tests/init.S`의 열여섯째 확인, `dsa/kernel/tests/binder.S`)이 게스트 안에서 `clock_gettime`으로 잰다. 시스템 콜 2만 번(`getppid`), 쪽 2천 개(`mmap`, 읽기, 쓰기, `munmap`), 프로세스 50개, binder 왕복 5천 번의 평균이다. 커널을 `maxcpus=4`로 다섯 번씩 띄웠다. 컨테이너 안(`--inside`)의 값도 거의 같다.

| 하는 일 | 값 |
| --- | --- |
| 시스템 콜 하나 | 6.3~7.5 µs (다른 일이 돌 때 10 µs까지) |
| 쪽 하나를 붙이고, 읽고, 쓰고, 떼기 | 고치기 전 317~343 µs, 고친 뒤(PR 1643) 218~264 µs |
| binder 호출과 답 | 프로세서 4개 70~85 µs, 1개 30~70 µs |
| 프로세스를 만들고, 끝내고, 기다리기 | 약 27 ms (CI 러너에서는 약 6 ms) |
| 그 프로세스가 프로그램 파일을 실행한 뒤 끝나기 | 고치기 전 약 52 ms, 고친 뒤(PR 1644, CI 실행 49521606240의 커널) 33~41 ms. 이때 `exec` 없는 프로세스는 30~37 ms였다(바쁜 PC, 튄 값 47과 91 ms 제외) |

binder 왕복은 프로세서가 하나일 때가 더 빠르다. 다른 프로세서를 깨우지 않기 때문이다.

**쪽 하나의 몫** (같은 PC, 커널 없이 격리 칸 하나로 3천 번 평균):

| 단계 | 값 |
| --- | --- |
| 붙이기(`WHvMapGpaRange`) | 22 µs |
| 붙인 쪽에 처음 닿고 나오기 | 17 µs |
| 이미 닿은 쪽에 쓰고 나오기 | 5.5 µs |
| 떼기(`WHvUnmapGpaRange`) | 11 µs |
| 없는 쪽에 닿아 나오기 | 7 µs |

위 확인은 읽은 다음에 쓰므로 0으로 찬 쪽을 먼저 붙이고 사본으로 바꾼다. 단계를 더하면 약 130 µs다. 나머지 약 90 µs는 나눠 재지 않았다.

**프로세스 하나의 몫** (같은 PC, 40번의 중앙값):

| 단계 | 값 |
| --- | --- |
| 바로 끝나는 프로세스를 띄우고 기다리기 | 11.0 ms (그중 `CreateProcess` 4.4 ms) |
| 격리 칸을 만들고 놓기 | 10.0 ms |
| 게스트 프로세스를 띄워 첫 요청을 받기까지 | 21.5 ms |
| 끝날 때까지 더하면 | 27.7 ms |

- **읽는 법:** 커널이 하는 일은 작고, 거의 모두 Windows가 호출 하나에 쓰는 시간이다. 그래서 줄이는 방법은 호출 수를 줄이는 것이다.
- **그래서 고친 것:** (1) 커널은 폴트를 처리할 때 같은 쪽을 두 번, `fork` 뒤에는 주소 공간 전체를 알린다. bbed63569부터 그때마다 떼고 다시 붙였다. 이제 달라진 쪽만 바꾼다. (2) `exec`는 호스트 프로세스와 격리 칸을 비우고 그대로 쓴다. `vfork`로 만든 프로세스는 부모와 주소 공간을 나눠 쓰므로 새로 띄운다.

**여러 쪽을 한 번에 붙이기** (같은 PC, 커널 없이, 2,048쪽을 묶음으로 나눠 폴트 하나에 묶음 하나를 붙이고 모든 쪽에 닿는다. 세 번 잰 쪽 하나의 값):

| 묶음 | 붙이기만 | 붙이고 바로 채우기 |
| --- | --- | --- |
| 1쪽 | 44~48 µs | 37~39 µs |
| 4쪽 | 18~21 µs | 10~12 µs |
| 16쪽 | 13~14 µs | 3~4 µs |
| 64쪽 | 10~14 µs | 1.1~1.6 µs |

- **채우기:** `WHvMapGpaRange`는 범위를 적어 두기만 하고, 쪽마다 첫 터치에서 하이퍼바이저가 프로세서를 멈춘다. `WHvAdviseGpaRange`(`WHvAdviseGpaRangeCodePopulate`)를 부르면 그 일을 한 번에 한다. 하이퍼바이저가 세는 쪽 폴트가 16쪽에 22번에서 0번이 된다. 그래서 붙일 때마다 부른다(PR 1646). 이미 메모리에 있는 8 MiB를 채워도 작업 집합은 12 KiB만 늘고 전용 메모리는 그대로였다. 붙이고 닿지 않는 쪽에는 쪽마다 약 0.6 µs가 더 든다.
- **아직 줄일 수 있는 것:** 파일의 쪽은 커널이 이미 여러 개씩 붙인다. 익명 메모리는 폴트 하나에 한 쪽이다. 커널의 mTHP를 켜면 여러 쪽이 된다. 그러려면 `arch/hosted`에 2 MB 쪽의 정의가 있어야 하고(`HAVE_ARCH_TRANSPARENT_HUGEPAGE`), 메모리를 더 쓸 수 있으므로 켜기 전에 재야 한다.

**고친 뒤의 값** (조용한 PC, `maxcpus` 4와 16으로 세 번씩, CI 실행 49526747484의 커널):

| 하는 일 | 값 |
| --- | --- |
| 시스템 콜 하나 | 5.7~7.0 µs |
| 쪽 하나를 붙이고, 읽고, 쓰고, 떼기 | 199~241 µs |
| 프로세스를 만들고, 끝내고, 기다리기 | 19.9~22.1 ms |
| 그 프로세스가 프로그램 파일을 실행한 뒤 끝나기 | 21.1~22.5 ms |
| `fork`한 자식이 물려받은 쪽 하나를 읽기 | 5.0~6.7 µs |
| binder 호출과 답 (`maxcpus` 4) | 53~57 µs |

- **물려받은 쪽:** `fork`한 자식의 쪽 표에는 부모의 쪽이 "아직 안 쓴 쪽"으로 들어 있어, 전에는 쪽마다 폴트가 하나씩 났다. 이제 폴트 하나가 같은 64 KB 안의 안 쓴 쪽을 함께 붙인다(PR 1651). 고치기 전의 값은 커널로 재지 않았다. 커널 없이 잰 한 쪽의 값(붙이고 채워 37~39 µs)에 커널의 일을 더한 것이 그 자리다. 대가로 메모리가 모자랄 때 커널이 그런 쪽을 한 번은 쓰는 중으로 볼 수 있다.
- **거둔 쪽을 모든 스레드에서 없애기:** 커널이 쪽을 거두면, 같은 프로세스의 스레드가 다른 프로세서에서 도는 동안에는 그 프로세스가 변경을 적용했다고 할 때까지 기다린다(PR 1649). 두 쪽이 깨어 있으면 0.85 µs다. 게스트 프로세스의 제어 스레드가 자다 깨어나야 할 때의 값은 재지 않았다. 전에는 기다리지 않아, 거둔 쪽에 20 ms 동안 3,900만 번 더 쓰는 것을 시험이 보였다.
- **커널이 쓰는 메모리:** 추적, 이벤트, 소켓을 켜자(PR 1637) 커널이 시작할 때 쓸 수 있는 메모리가 60,688 KB에서 58,368 KB로 줄었다(2.3 MB).
- **PC에서 프로세서를 모두 쓰면 여섯째 확인이 멈춘다:** 그 확인은 프로세서마다 스레드 하나가 동시에 돌아야 끝난다. 이 PC에서는 21개부터 멈춘다. 커널 없이 호스트 스레드만으로 같은 일을 시켜도 21개부터 막히고, 그동안 논리 프로세서 20번과 21번은 한 번도 쓰이지 않았다(Windows가 저전력 코어 둘을 쓰지 않은 것으로 보인다). 커널의 결함이 아니므로 PC에서는 `maxcpus=16`으로 돌린다.
- **재지 않은 것:** 큰 프로세스(zygote)의 `fork`, 쪽이 많은 프로그램의 `exec`, 객체나 fd가 든 binder 호출만의 값, 화면이 떠 있을 때의 값.

## R115. 호스트 파일의 쪽을 격리 칸에 바로 붙이기 (2026-12-15)

질문: 새 구조는 파일의 캐시를 하나만 둔다(FR-51). 그러려면 게스트 프로세스가 `mmap`한 파일의 쪽이 커널이 따로 읽어 둔 복사본이 아니라 호스트의 파일 캐시에 있는 쪽이어야 한다. Windows에서 파일의 view를 격리 칸에 그대로 붙일 수 있는가, 익명 메모리는 늘지 않는가, 두 쪽이 쓴 것이 서로 보이는가.

답: **된다.** 격리 칸 안의 코드가 호스트 파일 256 MiB를 모두 읽어도 프로세스의 전용 메모리는 view의 쪽 표 몫인 516 KiB만 늘고, view를 놓으면 돌아온다. 게스트 코드가 쓴 값은 `ReadFile`에, `WriteFile`로 쓴 값은 게스트 코드에 보인다. 제약은 둘이다: 붙어 있는 파일은 줄일 수 없고, 한 쪽 단위로 붙이려면 placeholder를 써야 한다.

- **환경:** Windows 11 Pro 빌드 26300, Core Ultra 7 155H, NTFS, Rust 릴리스 빌드. 커널 없이 `dsx-syscall`의 격리 칸 하나로, 소유자가 쓰는 PC에서 한 번 쟀다.
- **방법:** 쪽마다 다른 값이 든 256 MiB 파일을 만들고 `CreateFileMappingW`와 `MapViewOfFile`로 view를 만들어 `Compartment::attach`(`WHvMapGpaRange` 뒤 채우기)로 붙인다. 격리 칸 안의 코드가 쪽마다 8바이트를 읽거나 더한다.

| 잰 것 | 결과 |
| --- | --- |
| 256 MiB를 한 번에 붙이고 채우기 | 75~93 ms (쪽마다 1.1~1.4 µs) |
| 붙인 뒤 쪽마다 읽기 | 쪽마다 0.02~0.06 µs |
| 64 KiB씩, 폴트가 날 때 붙이고 읽기 (폴트 포함) | 쪽마다 3.2 µs |
| 모두 읽은 뒤의 전용 메모리 | 888 KiB에서 1,404 KiB, view를 놓으면 888 KiB |
| 모두 읽은 뒤의 작업 집합 | 5 MiB에서 261 MiB, view를 놓으면 5 MiB (공유 쪽이다) |
| 64 MiB에 쓴 뒤의 전용 메모리 | 1,404 KiB 그대로 |
| 게스트가 쓴 값을 `ReadFile`로, `WriteFile`로 쓴 값을 게스트가 읽기 | 둘 다 보인다 |
| 한 쪽을 바꾸고 `FlushViewOfFile`과 `FlushFileBuffers` | 8.2~9.0 ms |
| 붙어 있는 파일을 늘리기 | 된다 |
| 붙어 있는 파일을 줄이기 | 안 된다 (오류 1224, `ERROR_USER_MAPPED_FILE`) |
| 붙어 있는 파일을 지우기 | 된다 |
| view를 놓은 뒤 줄이기 | 된다 (섹션 핸들도 닫혀 있어야 한다, R116) |
| 파일의 4 KiB 자리에서 시작하는 view | `MapViewOfFile`은 안 되고(오류 1132), placeholder와 `MapViewOfFile3`은 된다 |
| 한 쪽짜리 view를 바꿔 끼우기 | 2.5 µs |

- **읽는 법:** 작업 집합에는 파일 캐시의 쪽이 들어가므로, 이 구조의 메모리를 작업 집합으로 재면 파일 몫이 DSA의 것으로 보인다. FR-51의 기준대로 익명(전용) 메모리와 공유 메모리를 나눠 재야 한다.
- **설계에 주는 것:**
  1. 호스트 파일의 쪽을 게스트 프로세스에 바로 붙이는 길이 있으므로, 파일을 커널의 페이지 캐시에 복사하지 않아도 된다. `MAP_PRIVATE`에 쓸 때만 커널이 그 쪽을 익명 메모리로 복사한다.
  2. 커널에서는 파일의 쪽에 커널이 아는 주소가 있어야 한다. 커널에 이미 있는 길은 DAX(`FS_DAX`)인데 이 판에서는 `ZONE_DEVICE`가, 그것은 다시 `MEMORY_HOTPLUG`, `MEMORY_HOTREMOVE`, `SPARSEMEM_VMEMMAP`이 필요하다. `arch/hosted`에는 아직 하나도 없다. `struct page` 없이 주소만 붙이는 길(`VM_PFNMAP`)은 그 설정이 필요 없지만, 그런 쪽을 `get_user_pages`로 잡을 수 없다(`O_DIRECT`와 `process_vm_readv`가 쓴다). 셋째 길과 비교는 R116에 있다.
  3. 파일을 줄이는 일(`ftruncate`)은 그 파일의 view를 모든 프로세스에서 먼저 놓고 해야 한다. 커널은 줄일 때 그 범위의 쪽을 모든 프로세스에서 거두므로(PR 1649부터는 다 거둘 때까지 기다린다) 그 뒤에 호스트의 view를 놓고 줄이면 된다. view가 줄이는 범위 밖도 보고 있으면 그것도 놓았다가 다시 붙여야 한다.
  4. 이 길은 호스트 폴더의 파일에도, 이미지 파일 하나에도 쓸 수 있다. 시스템 이미지와 `/data`를 어떤 모양으로 둘지(Q21)는 이 실험이 정하지 않는다.
- **재지 않은 것:** 디스크에서 처음 읽는 값(파일을 막 쓴 뒤라 캐시에 있었을 수 있다. 캐시를 비우려고 버퍼 없이 열었지만 비워졌는지 확인하지 않았다), 갑작스러운 종료 뒤 `fsync`한 데이터가 남는지, 두 게스트 프로세스가 같은 파일을 붙였을 때, 메모리가 모자랄 때 호스트가 붙은 쪽을 거두는지, 파일 수천 개를 붙였을 때의 핸들과 view의 값, Linux와 macOS 호스트.

## R116. 커널이 호스트 파일의 쪽을 받는 길 (2026-12-15)

질문: 호스트 파일의 쪽을 격리 칸에 붙일 수는 있다(R115). 그 쪽이 커널에게는 무엇이어야 하는가. 커널의 파일 시스템, `mmap`, `futex`, `O_DIRECT`, `process_vm_readv`가 모두 그 쪽을 다룬다.

답: **커널의 보통 페이지 캐시 쪽으로 두고, 그 쪽 밑의 메모리만 호스트 파일의 view로 바꿔 끼운다.** 커널은 아무것도 다르게 보지 않고, 바꿔 끼우는 데 64 KiB 묶음 하나에 약 3 µs다.

| 길 | 커널이 보는 것 | 문제 |
| --- | --- | --- |
| 1. DAX | 장치 메모리의 쪽 | `ZONE_DEVICE`가 필요하고, 그것은 `MEMORY_HOTPLUG`, `MEMORY_HOTREMOVE`, `SPARSEMEM_VMEMMAP`을 요구한다. `arch/hosted`에 하나도 없다 |
| 2. `VM_PFNMAP` | `struct page`가 없는 주소 | `get_user_pages`가 안 된다. 그래서 파일을 붙인 메모리의 공유 `futex`, `O_DIRECT`, `process_vm_readv`가 실패한다. 뒤의 것은 충돌 기록이 라이브러리의 쪽을 읽을 때 쓴다 |
| 3. 쪽 밑을 바꿔 끼우기 | 보통 페이지 캐시의 쪽 | 커널에는 없다. 호스트 쪽에서 커널의 물리 메모리를 여러 view로 나눠야 한다 |

- **셋째 길:** 파일 시스템의 `read_folio`가 커널에서 빈 쪽을 받은 뒤, 호스트에 "이 물리 주소를 이 파일의 이 자리로 하라"고 말한다. 호스트는 커널 메모리의 그 자리를 놓고 파일의 view를 끼운다. 쪽의 내용은 호스트 파일 캐시의 것이고 복사본은 없다. 커널이 그 쪽을 거두면 호스트가 익명 메모리로 되돌린다.
- **환경:** R115와 같은 PC, 커널 없이, 한 번 쟀다. 512 MiB 파일(4 KiB 묶음은 그중 64 MiB)을 쓴 직후라 캐시에 있었다.
- **방법:** 1 GiB를 placeholder로 잡고 `SEC_RESERVE` 섹션(커널의 물리 메모리 구실)을 묶음마다 view로 끼운다. 그다음 묶음마다 `UnmapViewOfFile2`(`MEM_PRESERVE_PLACEHOLDER`)로 놓고 `MapViewOfFile3`(`MEM_REPLACE_PLACEHOLDER`)로 파일의 view를 끼우고, 쪽마다 한 번 읽고, 다시 되돌린다.

| 잰 것 | 64 KiB 묶음 | 16 KiB 묶음 | 4 KiB 묶음 |
| --- | --- | --- | --- |
| 파일의 view로 바꿔 끼우기 (묶음 하나) | 3.1 µs | 3.1 µs | 2.9 µs |
| 바꿔 끼운 뒤 첫 터치 (4 KiB 쪽 하나) | 1.2 µs | 1.2 µs | 1.5 µs |
| 익명 메모리로 되돌리기 (묶음 하나) | 12.9 µs | 6.3 µs | 3.7 µs |
| 묶음 하나의 호스트 커널 메모리 (비페이징 풀) | 약 290바이트 | 약 290바이트 | 약 290바이트 |

| 견줄 값 | 4 KiB | 64 KiB |
| --- | --- | --- |
| `ReadFile`로 복사 | 2.7 µs | 14.5 µs |
| `WriteFile`로 복사 | 3.1 µs | 19.3 µs |

- **전용 메모리:** 파일의 view를 끼우고 512 MiB를 모두 읽어도 익명 view일 때와 같았다(1,728 KiB).
- **view의 값:** 512 MiB를 64 KiB씩 나누면 프로세스마다 비페이징 풀 2.3 MB다. 4 KiB씩이면 그 16배다. 비페이징 풀은 호스트가 거둘 수 없는 메모리이므로, 메모리 전체를 미리 나누지 않고 파일이 들어오는 자리만 나눠야 하고 묶음은 클수록 좋다. 그런데 이미 붙어 있는 view는 일부만 뗄 수 없다(`UnmapViewOfFile2`는 view 전체를 뗀다). 지금 커널의 물리 메모리는 view 하나이므로, 도는 중에 아무 쪽이나 바꿔 끼울 수는 없다. 파일의 쪽이 들어갈 물리 주소를 따로 두고 그곳만 64 KiB씩 나눠야 한다. 그 자리의 `struct page`가 차지하는 메모리(4 KiB 쪽마다 64바이트, 1 GiB에 16 MiB)를 어떻게 줄일지는 아래 "고른 길을 고친 것"에 있다.
- **`ftruncate`:** view가 하나도 없어도 파일의 섹션 핸들이 열려 있으면 줄이기가 실패한다(오류 1224). 핸들까지 닫으면 된다. 그래서 파일을 줄일 때는 모든 프로세스의 view와 섹션을 놓아야 한다.
- **설계에 주는 것:**
  1. 게스트 프로세스마다 커널 메모리 전체의 view가 따로 있으므로, 커널 프로세스에서 바꿔 끼운 자리는 게스트 프로세스에 저절로 보이지 않는다. 주소 공간의 변경 큐가 "풀의 자리" 말고 "파일과 그 안의 자리"도 말할 수 있어야 하고, 게스트 프로세스는 그 파일의 view를 격리 칸에 붙인다.
  2. `read`와 `write`는 페이지 캐시를 거치지 않고 호스트의 `ReadFile`, `WriteFile`로 바로 한다. `mmap`된 쪽도 같은 호스트 캐시이므로 둘이 어긋나지 않는다. 커널의 쪽은 `mmap`에만 쓴다.
  3. 바꿔 끼우기 전에 그 자리의 익명 쪽을 호스트에 돌려줘야 한다(R108). 그러지 않으면 커널이 전에 쓴 쪽이 섹션에 남아 commit을 차지한다.
  4. 시스템 이미지와 `/data`의 모양(Q21)이 무엇이든 이 길은 같다.
- **고른 길을 고친 것 (같은 날, 커널 소스로 확인, 재지는 않음):** 파일용 자리는 1번 길의 장치 메모리(`ZONE_DEVICE`)로 만들고, 그 밑을 3번처럼 호스트 파일의 view로 바꿔 끼운다. 처음에 1번을 뺀 까닭은 `arch/hosted`에 필요한 설정이 없어서였는데, 만드는 편이 낫다.
  - **관리 메모리:** `SPARSEMEM_VMEMMAP`은 `struct page`를 정해진 주소 범위에 두고 그 밑의 메모리를 나중에 붙인다. 장치 메모리는 2 MiB 단위로 더할 수 있다(`SUBSECTION_SIZE`, `check_pfn_span`). 파일 2 MiB에 32 KiB이고, 쓰지 않은 자리에는 들지 않는다.
  - **보통 쪽과의 차이:** 이 판의 `fs/dax.c`는 쪽을 `vmf_insert_page_mkwrite`로 끼우고 `folio->mapping`을 채운다. 그래서 `get_user_pages`가 되고 공유 `futex`와 `process_vm_readv`가 되어야 한다. 거절되는 것은 장기 고정(`FOLL_LONGTERM`)이다(`mm/gup.c`의 `vma_is_fsdax` 검사).
  - **메모리 모델을 바꾼 값:** 64 MiB를 준 커널이 쓸 수 있는 메모리가 54,716 KB에서 54,696 KB가 됐다. 앞뒤 커널을 번갈아 세 번씩 돌린 값(시스템 콜 5.6~7.2 µs와 6.1~6.6 µs, 쪽 하나 190~222 µs와 203~211 µs, `fork` 왕복 20.5~21.7 ms와 20.7~21.2 ms)은 서로의 흔들림 안에 있다(같은 PC, `maxcpus=4`, CI 실행 49526747484와 49534422154의 커널).
  - **파일의 마지막 조각:** `MapViewOfFile3`으로 placeholder를 바꿀 때 길이를 쪽의 배수로 올려 주면 파일 끝을 넘는다고 거절하고(오류 5), 0(끝까지)도 거절한다(오류 87). 남은 바이트 수를 그대로 주면 되고, placeholder는 그 바이트가 차지하는 쪽만큼이어야 한다.
  - **3번을 그대로 쓰지 않는 까닭:** 페이지 캐시의 쪽은 커널이 아무 물리 주소에서나 고르는데, 그 주소는 나눌 수 없는 view 안에 있다. 장치 메모리는 파일 시스템이 자리를 고른다.
- **재지 않은 것:** 게스트 프로세스까지 이은 전체 경로, 디스크에서 처음 읽는 값, 커널이 쪽을 거두고 되돌리는 일이 잦을 때, 여러 프로세스가 같은 파일을 쓸 때, Linux와 macOS 호스트(`mmap(MAP_FIXED)`로 같은 일을 할 수 있을 것으로 보인다).

## R117. 커널이 호스트 폴더를 바로 읽을 때의 비용 (2026-12-15)

- **물음:** 커널의 파일 시스템이 호스트 폴더를 호스트의 파일 호출로 바로 읽으면(FR-29, `mount -t hosted`) 파일 하나를 보고 읽는 데 얼마나 드는가.
- **환경:** Windows 11 26300, Core Ultra 7 155H, NTFS, release 빌드, `maxcpus=4`, CI 실행 49543550905의 커널. 14바이트 파일 하나. 게스트 값은 500번의 평균을 여러 번 잰 범위이고, 호스트 값은 5,000번의 평균을 세 번 잰 범위다.

| 잰 것 | 게스트 프로그램에서 | 커널 프로세스의 호스트 코드 | Windows 프로그램(Rust `std`) |
|---|---|---|---|
| 파일 하나 보기(`stat`) | 135~174 µs | 35~38 µs | 23~27 µs |
| 열고 읽고 닫기 | 150~332 µs | 47~60 µs | 37~46 µs |

- **어디에 드는가:** 게스트의 `stat` 한 번에 호스트 호출이 두 번이다. 경로 끝에서 이름이 그대로인지 물을 때 한 번, 속성을 낼 때 또 한 번이고, 커널 안에서 부르면 한 번이 평균 46 µs다. 열기도 이름 확인과 열기로 두 번이다.
- **호스트 코드가 `std`보다 긴 까닭:** 연 파일이 실제로 어디에 있는지 묻는 호출(`GetFinalPathNameByHandleW`)이 더 있다. 폴더 밖으로 나가는 링크를 막는 검사라 뺄 수 없다.
- **두 번을 한 번으로 줄인 결과(PR 1665, CI 실행 49546187857의 커널):** 앞 커널과 번갈아 네 번씩 돌렸을 때 파일 하나 보기가 평균 108 µs(85~141)에서 75 µs(54~98)로 줄었다. 열고 읽고 닫기는 평균 162 µs와 145 µs이고 서로의 흔들림 안이다.
- **쓰지 않은 방법:** 마지막 이름을 확인하지 않고 속성을 낼 때만 물으면 `access`와 `chdir`이 이미 지워진 파일을 있다고 답하게 되므로, 그 방법은 쓰지 않는다.
- **이 시험이 찾은 커널의 빈틈 둘:** 커널 자신의 메모리를 조심해서 읽는 함수가 프로세스의 표를 보고 있었고(PR 1662), 공통 설정에 사용자 구분이 꺼져 있었다(PR 1663). 둘 다 `arch/hosted`를 처음 쓸 때부터 있었고, 앞선 시험이 닿지 않던 곳이다.
- **다른 값은 그대로다:** 앞 커널(49536351533)과 번갈아 네 번씩 돌렸을 때 시스템 콜 5.4~6.0 µs와 5.4~6.4 µs, `fork` 왕복 24.8~29.0 ms와 23.5~29.0 ms로 서로의 흔들림 안에 있다.
- **Windows에서 파일을 만든 시각은 파일을 구별하는 데 쓸 수 없다:** 방금 사라진 파일의 이름을 다른 파일이 받으면 Windows가 사라진 파일의 만든 시각까지 준다(이름 바꾸기에서 확인했다). 그래서 이름을 바꾼 파일이 다른 파일로 보였다. NTFS의 파일 번호에는 그 자리를 몇 번 썼는지가 들어 있어 번호만으로 구별된다.
- **마지막으로 쓴 시각:** 파일에 쓴 핸들과 다른 핸들로 시각을 정하면, 쓴 핸들이 닫힐 때 Windows가 시각을 다시 적을 수 있다. 그래서 쓰려고 연 핸들에도 같은 시각을 정하고, 그 뒤에 또 쓰면 Windows가 다시 적게 한다.
- **쓰기의 비용(PR 1666, CI 실행 49549112379의 커널, 이 PC에서 세 번):** 파일을 만들어 14바이트를 쓰고 닫고 지우기가 694~769 µs다. 같은 실행에서 파일 하나 보기는 56~69 µs, 열고 읽고 닫기는 129~135 µs다.
- **컨테이너 안에서 지우려면 파일마다 삭제 권한이 있어야 한다:** Windows는 같은 권한을 사용자와 컨테이너 양쪽에 묻는다. 폴더의 "하위 항목 삭제" 권한만 컨테이너에 주면, 사용자가 "수정" 권한만 가진 폴더(이 PC의 D:)에서 이름 바꾸기와 지우기가 거부된다. CI의 폴더에서는 드러나지 않았다.

## R118. 호스트 폴더의 파일을 매핑할 때의 비용 (2026-12-15)

질문: R116에서 정한 길(장치 메모리의 쪽 밑에 호스트 파일의 view를 끼우기)이 커널과 게스트 프로세스까지 이어졌을 때 얼마나 드는가.

답: **파일 64 KiB를 매핑해 한 번 쓰고 거두는 데 이 PC에서 약 0.14~0.19 ms다.** 그중 얼마가 폴트이고 얼마가 거두기인지는 나눠 재지 않았다.

- **방법:** 커널 시험 프로그램의 열아홉째 확인이 40 MiB 파일을 공유로 매핑해 64 KiB마다 1바이트를 쓰고 `munmap`한다. 이것을 두 번 하고, 파일을 비우고 지우는 시간까지 넣어 조각 1,280개로 나눈다. 커널은 CI 실행 49559108454가 만든 것이고 `maxcpus=4`다.

| 어디서 | 조각 하나 |
| --- | --- |
| 이 PC, 컨테이너 밖 (세 번) | 149.6, 157.2, 159.3 µs |
| 이 PC, 컨테이너 안 (세 번) | 141.7, 192.2, 192.9 µs |
| CI의 Windows 러너 (밖과 안 한 번씩) | 136.9, 135.0 µs |

- **폴트 하나에 64 KiB:** 건드린 쪽만이 아니라 그 묶음의 쪽 16개를 함께 붙인다. 폴트 한 번이 쪽 하나보다 훨씬 비싸다(R114).
- **관리 메모리:** 파일의 쪽을 관리하는 기록은 16 MiB씩 만든다(256 KiB). 2 MiB씩 만들 수도 있지만, 만들 때마다 커널 전체가 잠시 기다린다. 매핑이 사라지면 빈 것 하나만 남기고 돌려준다.
- **설정이 말없이 빠진 일:** `MEMORY_HOTREMOVE`와 `ZONE_DEVICE`는 `MIGRATION`이 있어야 하는데 tinyconfig가 그것을 끈다. kconfig는 조건이 안 맞는 설정을 알리지 않고 뺀다. 그래서 커밋 6719aecbb(PR 1669)의 커널 시험은 그 코드 없이 통과했다. 이제 `build.sh`가 `hosted.config`의 설정이 하나라도 빠지면 멈춘다(PR 1671).
- **Windows에서 확인한 것:** 매핑된 파일도 이름을 바꾸고, 덮어쓰고, 지울 수 있다. 줄이기는 view와 섹션 핸들이 모두 닫혀야 된다. 커널 안에서 기다리는 프로세스도 그것을 쥐고 있으므로, 그 프로세스에도 변경을 적용하게 한 뒤 핸들을 닫는다.
- **재지 않은 것:** 디스크에서 처음 읽는 값(파일은 캐시에 있었다), 폴트와 거두기를 나눈 값, 큰 파일을 읽을 때의 익명 메모리(B5의 끝난 조건), `fsync` 뒤 전원이 꺼졌을 때 디스크에 남는 내용.

## R119. 큰 파일을 읽을 때와 메모리를 놓을 때의 호스트 메모리 (2026-12-16)

질문: 새 구조에서 큰 파일을 읽으면 호스트의 익명 메모리가 느는가. 프로그램이 놓은 메모리는 호스트로 돌아가는가.

답: **`read`는 늘리지 않고, `mmap`은 매핑한 동안만 파일의 약 2.6%를 쓴다. 놓은 메모리는 PR 1673부터 돌아간다.** 그 전에는 커널 프로세스와 게스트 프로세스가 모두 쥐고 있었다.

- **환경:** 소유자 PC(Windows 11 Pro 빌드 26300), `maxcpus=4`, 커널 메모리 64 MiB, 컨테이너 밖. 앞 커널은 CI 실행 49559108454, 새 커널은 49569209153의 것이다.
- **방법:** 커널 안의 시험 프로그램을 측정용으로 바꿔 끼운다. 단계마다 멈추게 하고, 커널의 빈 메모리(`sysinfo`)와 두 호스트 프로세스의 작업 집합, 전용 메모리, 비페이징 풀을 읽는다.

**1 GiB 파일** (앞 커널):

| 단계 | 커널의 빈 메모리 | 커널 프로세스의 전용 / 비페이징 풀 | 게스트 프로세스의 전용 / 비페이징 풀 |
| --- | --- | --- | --- |
| 시작 | 53,188 KB | 6,388 / 71 KB | 1,132 / 7 KB |
| `read`로 끝까지 | 53,016 KB | 6,388 / 71 KB | 1,132 / 7 KB |
| `mmap`으로 끝까지 | 36,112 KB | 10,800 / 5,688 KB | 6,048 / 2,183 KB |

- 매핑의 값은 쪽의 기록(1 GiB에 16 MiB)과, 64 KiB마다 두 프로세스에 하나씩인 view다.
- 거둔 뒤 10초를 기다리면 커널의 빈 메모리가 52.8 MB로 돌아오고, 세 번 되풀이해도 줄지 않는다. 비페이징 풀은 앞 커널에서 1,332 KB, 새 커널과 호스트에서 308 KB가 남는다. 308 KB가 무엇인지는 찾지 않았다.

**익명 32 MiB를 쓰고 놓기** (작업 집합, 놓은 뒤는 앞 커널에서 4초, 새 커널에서 20초 뒤):

| 단계 | 커널 프로세스, 앞 | 커널 프로세스, 새 | 게스트 프로세스, 앞 | 게스트 프로세스, 새 |
| --- | --- | --- | --- | --- |
| 시작 | 22,784 KB | 22,796 KB | 5,060 KB | 5,060 KB |
| 쓴 뒤 | 55,648 KB | 55,660 KB | 38,484 KB | 38,480 KB |
| 놓은 뒤 | 55,720 KB | 23,708 KB | 38,684 KB | 5,920 KB |

앞 커널은 20초를 기다려 재지 않았다. 앞 커널에는 호스트에 알리는 코드가 없어 더 기다려도 돌아올 길이 없다. 새 호스트에 앞 커널을 돌리면 게스트 프로세스만 내려가고(5,900 KB) 커널 프로세스는 그대로였다(55,680 KB, 4초 뒤).

- **돌려주는 길:** 커널의 `PAGE_REPORTING`이 놓은 덩어리를 모아 알리고 호스트가 `DiscardVirtualMemory`로 버린다(R108). 쪽을 붙였던 프로세스마다 작업 집합에서도 빠져야 RAM이 돌아온다. 게스트 프로세스는 쪽을 뗄 때 자기 view에 `VirtualUnlock`을 부른다. 잠그지 않은 쪽에 부르면 내용은 두고 작업 집합에서만 빠진다(쪽 16개에 약 5 µs).
- **돌아오지 않는 것:** 64 KiB로 모이지 않는 조각과, 섹션의 커밋 양(R108).
- **비용** (앞뒤 커널과 호스트를 번갈아 열두 번, 중앙값):

| 잰 것 | 앞 | 새 |
| --- | --- | --- |
| 시스템 콜 | 6.0 µs | 6.0 µs |
| 쪽 하나를 매핑하고 쓰고 거두기 | 183 µs | 199 µs |
| 프로세스 하나 | 29.8 ms | 29.8 ms |
| `exec`까지 | 31.6 ms | 30.8 ms |
| 매핑한 파일 64 KiB | 185 µs | 156 µs |

  쪽 하나의 값은 여섯 번씩 잰 앞선 비교에서도 늘었다(평균 209에서 237 µs). 알리는 크기를 64 KiB와 4 MiB로 바꿔도 차이는 없었다.

- **거두는 동안의 기다림:** 1 GiB를 거둔 직후 64 KiB 매핑을 200번 하면 가장 긴 한 번이 3.1~3.4초였고, 고친 뒤 0.64~0.79 ms다(세 번씩). 기록을 돌려주는 동안 잠금을 쥔 탓이었다(커밋 f26b708ae, PR 1670).
- **재지 않은 것:** Android가 쉴 때의 메모리(B7), 앱 여럿이 쪽을 나눌 때, Linux 호스트.

## R120. 매핑한 파일의 디스크가 도중에 사라질 때 (2026-12-16)

질문: 게스트가 호스트 파일을 매핑해 둔 채 그 디스크가 빠지면 커널과 게스트 프로세스에는 무엇이 오는가. 디스크를 빼지 않고 시험할 방법이 있는가.

답: **커널의 코드에는 `EXCEPTION_IN_PAGE_ERROR`가 오고, 격리 칸 안의 코드는 붙어 있는 쪽인데도 "메모리가 없다"(`WHvRunVpExitReasonMemoryAccess`)로 나온다.** 두 번째는 처음 만지는 쪽과 구별되지 않아서, 커널이 할 일이 없다고 보고 되돌려 보내면 끝없이 되풀이한다.

- **환경:** 소유자 PC(Windows 11 Pro 빌드 26300, NTFS), `maxcpus=4`. 앞 커널은 CI 실행 49569209153, 새 커널은 49581638027의 것이다.
- **시험하는 방법:** Windows의 Cloud Files API를 쓴다. 관리자 권한이 필요 없다.
  1. 폴더를 sync root로 등록하고, 호스트 캐시를 거치지 않고 파일을 쓴다(캐시에 남은 쪽은 사라지지 않는다).
  2. 게스트가 그 파일을 매핑한 뒤, 파일을 자리표시로 바꾸고 내용을 걷어 낸다(`CfDehydratePlaceholder`). 매핑한 view가 있어도 된다.
  3. Windows가 내용을 달라고 하면 거절한다. 쪽을 만진 쪽에서는 디스크 읽기 실패와 같다.
- **되지 않은 방법:** 내용이 없는 자리표시를 그대로 매핑하면 섹션을 만들 때 Windows가 파일 전체를 채우려다 실패한다. 트랜잭션으로 연 파일을 되돌려도 쪽은 그대로 읽힌다.

| 만지는 길 | 앞 커널 | 새 커널 |
| --- | --- | --- |
| 게스트 코드가 읽기 | 시험의 제한 시간 30초까지 되풀이 | `SIGBUS` |
| 사적인 매핑에 쓰기 | `SIGBUS` | `SIGBUS` |
| `process_vm_readv` | 호출이 없음(`ENOSYS`) | `EFAULT` |
| `futex`로 값을 바꾸기 | 커널이 멈춤 | `EIO` |

- **고친 방법:** 이미 붙어 있던 쪽을 또 만졌을 때만 커널이 그 쪽의 1바이트를 조심해서 읽어 본다. 처음 만지는 쪽에는 드는 것이 없다.
- **한계:** 디버거의 읽기(`ptrace`, `/proc/<pid>/mem`)는 커널의 그 함수에 실패를 알릴 길이 없어 0을 읽고, 커널 로그에 남는다.
- **확인하지 않은 것:** 실제 디스크를 뺐을 때(Windows가 실패를 알리기까지 걸리는 시간 포함), 사라진 디스크에 남은 쓰기, Linux 호스트.

## R121. `/data`를 ext4와 호스트 파일로 나눠 둘 때의 비용 (2026-12-16)

질문: PROJECT Q21. Linux의 이름, 소유자, 권한, SELinux 표시를 NTFS에 맡기지 않으면서(WSL1은 맡겼고 느리고 깨지기 쉬웠다) 캐시를 하나로 두는 방법이 있는가. 있다면 작은 파일이 쓸 만큼 빠른가.

답: **이름과 속성은 진짜 ext4에, 내용만 번호로 된 호스트 파일에 두는 방법이 남는다.** 커널 소스를 고치지 않고 된다. 호스트 파일을 미리 만들어 돌려쓰면 작은 파일의 비용도 견딜 만하다. ext4 전체를 희소 파일 하나에 두고 DAX로 쓰는 방법은 공간 반환과 `fsync`에서 떨어졌다.

**방법의 비교** (소스를 읽은 것, 커널 5bdf44a6f):

| 방법 | 판단 |
| --- | --- |
| (a) `arch/hosted/fs`에 쌓는 파일 시스템을 새로 쓰기 | 남는다. 이름과 속성의 호출은 ext4로 넘기고 내용만 호스트 파일로 보낸다 |
| (b) overlayfs의 metacopy | 안 된다. 쓰려고 열면 내용을 ext4로 복사한다(`ovl_need_meta_copy_up`) |
| (c) ext4 전체를 희소 파일 하나에 두고 DAX | 아래 측정에서 떨어졌다. `ext4_should_enable_dax`가 암호화한 파일과 verity 파일을 빼므로 그 파일들은 캐시도 둘이 된다 |

**측정** (Core Ultra 7 155H, Windows 11 26300, NTFS 4 KiB 묶음, Samsung NVMe SSD, Defender 실시간 검사 켜짐, release, 커널 없이 호스트 프로그램만. 작은 파일은 4 KiB 10,000개, 두 번의 중앙값):

| 하는 일 | 시간 |
| --- | --- |
| 새 파일을 만들고 쓰고 닫기 | 280~348 µs (확장자 `.bin`이면 472~532 µs) |
| 열고 읽고 닫기 | 76~108 µs |
| 열고 지우고 닫기 | 121~165 µs |
| 열어 둔 빈 파일에 처음 쓰기 / 닫기 | 33 µs / 39~46 µs |
| 쓰던 파일을 0으로 줄이기 / 다시 쓰기 | 25 µs / 9 µs |
| 열어 둔 파일에서 읽기 | 4.6 µs |
| 이름 100,000개 읽기 | 처음 302 ms, 그다음 35~41 ms |
| 끝에 4 KiB를 잇고 flush | 95 µs |
| 저널 만들기, flush, DB 쓰기, flush, 저널 지우기 | 611 µs |
| 내용 flush 하나와 이름표 이미지 flush 둘 | 257 µs |

| 희소 파일 하나(c) | 결과 |
| --- | --- |
| view가 있는 파일에서 구멍 내기 | 된다 |
| 64 KiB보다 작은 구멍 | 하나도 돌려주지 않는다. 16 KiB 파일의 절반(121 MiB)을 흩어 지웠을 때 0 KiB가 돌아왔고, 이웃한 구멍 넷이 64 KiB를 채워도 같았다. 구멍 하나에 3.6 ms |
| 다른 곳에 500 MiB를 쓴 채 4 KiB flush | 202~235 ms. 파일이 따로이면 1 ms 이하 |
| 30만 조각 | 쓰기는 되지만 조각이 늘수록 느려진다(47, 76, 132 µs) |

- **읽는 법:** 만들기가 가장 비싸다. 지운 파일을 0으로 줄여 다음 파일로 돌려쓰면 만들고 쓰기가 약 300 µs에서 35 µs로 준다. 이름 바꾸기, 권한 바꾸기, 목록 보기, 빈 파일은 ext4 안에서 끝나 Windows를 부르지 않는다.
- **순서의 규칙:** 내용이 디스크에 닿은 뒤에 ext4가 그것을 가리키고, ext4가 놓은 것이 확정된 뒤에 호스트 파일을 지우거나 돌려쓴다. 이 두 가지가 갑작스러운 종료 뒤의 일치를 정한다.
- **남은 결정:** 내용의 암호화다(PROJECT Q21).
- **확인하지 않은 것:** 커널 안에서 도는 실제 비용, 갑작스러운 종료와 전원이 나간 뒤의 일치, 폴더 하나에 파일이 많을 때(빈 파일 100,000개를 만드는 데 92.6초로 하나에 0.9 ms였다. 폴더를 나눠야 하는지 재지 않았다), AOSP의 사용자 공간이 `/data`에 거는 조건, flush가 이 SSD의 전원이 나간 때까지 지키는지.

## R122. 게스트 프로세스에 47비트 주소를 주는 비용 (2026-12-16)

질문: 격리 칸의 물리 주소는 프로세서에 따라 39비트까지 좁을 수 있다. 그 위에서 게스트 프로세스에 호스트 프로그램과 같은 47비트를 주려면(INTENT D38) 메모리를 붙일 때 얼마가 더 드는가.

답: **잴 수 있는 차이가 없다.** 주소를 1 GiB 구역으로 나누고, 구역에 처음 메모리가 생길 때만 격리 칸의 자리를 하나 준다. 구역 안에서는 모든 것이 제자리라 쪽 하나를 붙이는 일은 앞과 같다.

- **참고한 설계:** 64비트 NT 커널은 길이가 하나이고, 32비트 프로그램과의 차이는 프로세스 안의 사용자 모드 층(WOW64)이 맞춘다. 주소의 한도는 프로세스마다 실행 파일이 정한다(`/LARGEADDRESSAWARE`. Microsoft Learn의 WOW64 Implementation Details, Memory Limits for Windows). 여기서도 커널과 앱은 47비트만 알고, 자리는 격리 칸 밖의 누구에게도 보이지 않는다.
- **쪽 표:** 구역마다 1 GiB 항목 하나, 512 GiB마다 4 KiB 표 하나다. 없던 항목을 채우는 일은 프로세서가 기억한 것을 지울 필요가 없다.
- **자리가 모자랄 때:** 자리는 물리 주소 폭만큼이고 4,095개까지다. 다 차면 비어 있는 구역, 없으면 오래된 구역이 자리를 내주고, 코드가 다시 만지면 돌아온다. 이때만 도는 스레드를 잠깐 꺼내 쪽 표의 기억을 지운다. 커널은 이 일을 모른다.

**측정** (Core Ultra 7 155H, Windows 11 26300, release, `maxcpus=4`, 같은 커널(CI 실행 49581638027)을 앞뒤 호스트로 번갈아 21번씩, 중앙값과 범위. 다른 일이 함께 도는 PC다):

| 하는 일 | 39비트 | 47비트 |
| --- | --- | --- |
| 시스템 콜 | 6.8 µs (5.7~8.5) | 6.3 µs (5.7~11.5) |
| 쪽 하나를 매핑하고 쓰고 거두기 | 228 µs (182~326) | 204 µs (173~425) |
| 프로세스를 만들고 끝내기 | 26.4 ms (20.4~33.9) | 25.5 ms (20.3~37.4) |
| 물려받은 쪽 하나 | 7.1 µs (5.8~10.8) | 7.8 µs (5.5~12.2) |
| 매핑한 호스트 파일 64 KiB | 179 µs (140~285) | 200 µs (118~270) |

- **시험:** 자리를 4개로 줄인 격리 칸에서 두 스레드가 일곱 구역과 코드의 구역을 계속 만지며, 값이 섞이지 않는지 본다. 이 PC에서 2초 동안 6,726~12,070번 읽어 틀린 값이 없었다. 구역 4,200개를 차례로 만지는 시험도 있다.
- **같이 고친 것:** 격리 칸이 첫 2 MiB를 주지 않아, 루트 프로세스가 그 아래를 고정해 매핑하면 매핑은 되고 쓰면 `SIGSEGV`였다. 이제 가장 낮은 주소는 커널의 `mmap_min_addr`만 정한다.
- **확인하지 않은 것:** 물리 주소 폭이 39비트인 프로세서, AMD 프로세서.
- **이어서 잰 것(주소 무작위 배치):** 47비트가 되어 x86-64와 같은 28~32비트만큼 무작위로 놓는다. 같은 커널(CI 실행 49595092905)을 켠 채로와 `norandmaps`로 번갈아 15번씩 돌린 중앙값은 프로세스 만들기 22.1 ms와 21.7 ms, `exec`까지 23.5 ms와 23.3 ms, 쪽 하나 222 µs와 213 µs다. 범위가 겹쳐 비용이 있다고 할 수 없다.

## R123. 호스트의 모든 프로그램에 게스트 파일을 경로로 보이는 방법 (2026-12-16)

질문: 새 구조에서 `\\dsx\Android`처럼 모든 프로그램이 여는 경로를 무엇으로 만드는가. 공개 문서만 읽었고, 만들어 보지 않았다.

| 호스트 | 방법 | 문서에서 확인한 것 | 걸리는 것 |
| --- | --- | --- | --- |
| Windows | WinFsp | `\\Server\Share` 앞머리를 가진 네트워크 파일 시스템을 만든다. Windows 7~11, x64와 ARM64 | 커널 드라이버를 설치한다. GPLv3에 FLOSS 예외가 있어, 자유 소프트웨어와 함께라면 고치지 않은 설치 파일을 배포할 수 있다. 화면과 문서에 저작권 표시와 저장소 링크가 필요하다 |
| Windows | 직접 만든 드라이버 | Microsoft의 증명 서명을 받아 배포한다 | EV 코드 서명 인증서와 하드웨어 개발자 등록이 필요하다 |
| Windows | ProjFS | 사용자 모드 프로그램이 파일을 폴더에 비춘다 | UNC 이름을 준다는 말이 없다 |
| Windows | 다른 포트의 SMB | Windows 11 24H2부터다 | 문서의 예가 모두 드라이브 문자에 연결하는 것이다 |
| Windows | WSL의 `P9rdr.sys`, `p9np.dll` | `\\wsl.localhost`를 만드는 부분이다 | 공개되지 않았다 |
| macOS | FSKit | 사용자 공간의 파일 시스템 확장이고 macOS 15.4부터다. Mac App Store로도 배포할 수 있다 | 블록 장치 없이 되는지, 사용자가 켜야 하는지, 어디에 마운트되는지는 문서에서 찾지 못했다. macFUSE는 커널 확장보다 느리다고 적는다 |
| macOS | File Provider | 시스템이 내용을 디스크에 복제해 둔다 | 게스트 파일의 사본이 생긴다 |

Linux의 FUSE는 커널 문서를 읽지 못해(404) 확인하지 않았다.

- **POSIX인 것만으로는 되지 않는다:** POSIX는 프로그램이 파일을 부르는 방법을 정한 것이다. 다른 커널이 가진 파일을 호스트의 프로그램이 보려면 호스트의 커널에 파일 시스템으로 붙어야 한다.
- **Android의 `/data`:** Android가 켜져 있는 동안에는 커널이 열쇠를 갖고 있어 암호화만으로는 막히지 않는다. 이 자리의 요청을 권한이 낮은 사용자(`adb shell`의 `shell`과 같은)로 처리하면 커널의 권한과 SELinux가 막는다.

**이어서 시험한 것(WinFsp 2.2, 소유자 승인으로 소유자 PC에 설치, Windows 11 26300).** 공식 MSI(서명 유효)를 조용히 설치했고 다시 시작할 필요가 없었다. 예제 `memfs-x64.exe`를 `-u \\dsx\Android`, `-u \\dsx\Ubuntu`로 일반 권한에서 띄웠다.

- 드라이브 문자 없이 두 경로가 모두 열린다. PowerShell, `cmd`의 `dir`, .NET의 파일 호출, `git init`이 되고 한글 파일 이름도 된다. 프로세스가 끝나면 경로도 사라진다.
- **되지 않은 것:** `\\dsx\` 자체의 목록(`dir \\dsx\`, `net view \\dsx`)은 "네트워크 경로를 찾지 못했습니다"다. `\\wsl$`처럼 설치한 운영체제가 모여 보이려면 따로 만들 것이 있다.
- **속도(세 번, 내용은 메모리에 있는 예제다):** 64 MiB 쓰기 766~1,004 MB/s, 읽기 1,817~2,278 MB/s. 4 KiB 파일 만들기 368~633 µs(D 드라이브 403~473), 열어 읽기 676~897 µs(D 드라이브 79~111).
- 시험하지 않은 것: 탐색기와 VS Code의 창, ARM64, Windows 10, 파일이 바뀐 알림.

**macOS(포럼 글과 Apple 문서, 재지 않음):** 블록 장치 없이 경로를 자원으로 주는 것(`FSPathURLResource`)은 macOS 26.0부터다. 한 개발자는 같은 파일 시스템의 CPU가 macFUSE에서 약 40%, FSKit에서 100~150%라 그만두었다고 적었다(https://developer.apple.com/forums/thread/799283). Apple 기술 지원은 읽기와 쓰기 길을 아직 많이 최적화하지 않았다고 답했다. 폴더 목록 호출이 평균 121 µs라는 글도 있다(https://developer.apple.com/forums/thread/793013). 조건을 맞춘 비교는 찾지 못했다.

## R124. 풀에서 나눠 준 메모리는 작업 관리자에 앱의 몫으로 보이지 않는다 (2026-12-16)

질문: 앱의 메모리가 작업 관리자에 앱별로 보이는가(INTENT D1의 표, SPEC FR-44).

답: **지금의 풀로는 기본 열에 보이지 않는다.** 풀은 커널 프로세스가 만든 페이징 파일 섹션이고 앱 프로세스는 그것을 같이 붙인다. Windows는 이런 쪽을 공유로 세고, 작업 관리자의 기본 "메모리" 열은 개인 작업 집합이다. 풀이 처음 생긴 때부터의 설계이고, 파일 캐시만이 아니라 앱의 힙도 같다.

측정(같은 PC, 프로세스 둘이 이름 있는 페이징 파일 섹션을 같이 붙임, `Win32_PerfFormattedData_PerfProc_Process`):

| 앱 쪽이 한 일 | 앱의 작업 집합 | 앱의 개인 작업 집합 | 커널 쪽의 개인 작업 집합 |
| --- | --- | --- | --- |
| 처음 | 159 MiB | 65 MiB | 73 MiB |
| 섹션에 200 MiB를 씀 | 359 MiB | 66 MiB | 74 MiB |
| 자기 메모리(`VirtualAlloc`)에 200 MiB를 더 씀 | 560 MiB | 266 MiB | 72 MiB |

- 앱의 몫으로 보이게 하려면 앱만 쓰는 쪽은 앱 프로세스의 개인 메모리여야 하고, 커널이 그 내용을 만질 때는 남의 프로세스 메모리를 읽고 써야 한다.
- 그 값: 4 KiB를 `ReadProcessMemory`로 읽는 데 1.7 µs, `WriteProcessMemory`로 쓰는 데 821 µs다(PowerShell에서 2만 번 평균, 한 번 잼). 쓰기 값은 `WriteProcessMemory` 자신의 몫이었다(R125).
- 정하지 않은 것: PROJECT Q33.

## R125. 앱의 메모리를 앱 프로세스의 개인 메모리에 두면 앱의 몫으로 보이고, 커널이 만지는 비용은 4 KiB에 약 2 µs다 (2026-12-16)

질문: 공유 풀 대신 앱 프로세스 자신의 메모리를 격리 칸에 붙이면, 격리 칸 안의 코드가 쓴 메모리가 앱의 몫으로 세어지는가(PROJECT Q33). 커널이 그 메모리를 만질 때 얼마가 드는가.

답: **세어진다. 비용은 시스템 콜 한 번(6.6 µs)보다 작다.** 커널에 넣은 것은 아직 없다. 호스트 기능만 따로 잰 것이다.

환경: 소유자 PC(Core Ultra 7 155H, Windows 11 빌드 26300), Rust 1파일 프로그램, 최적화 빌드.

**누구의 몫인가.** WHP 격리 칸에 200 MiB를 붙이고 게스트 코드가 쪽마다 쓴다. 두 번 돌려 같다.

| 붙인 메모리 | 앱의 개인 작업 집합 | 게스트가 처음 만지는 비용 |
| --- | --- | --- |
| 공유 섹션(지금의 풀) | 0 MiB | 12.0~12.5 µs/쪽 |
| 앱 프로세스의 `VirtualAlloc` | 200 MiB | 11.3 µs/쪽 |

- 붙이기만 하면 0이고 게스트가 만진 만큼만 는다. 작업 집합을 비우면 0이 되고, 다시 만지면 값이 그대로 돌아온다.
- 한 쪽씩 놓으면(`MEM_DECOMMIT`, 3.0~3.3 µs) 개인 작업 집합과 커밋이 바로 준다. 다시 얻으면(0.5 µs) 격리 칸에 새로 붙이지 않아도 게스트가 0으로 채워진 쪽을 본다.

**커널 쪽이 만지는 비용**(다른 프로세스에서, 세 번의 범위, µs).

| 크기 | 공유 섹션에 복사 | `ReadProcessMemory` | `WriteProcessMemory` | `NtWriteVirtualMemory` |
| --- | --- | --- | --- | --- |
| 8 B | 0.02 | 0.97~1.03 | 188~193 | 0.93~1.09 |
| 4 KiB | 0.44~0.49 | 1.9~2.4 | 201~328 | 1.8~2.1 |
| 64 KiB | 8.0~8.3 | 12.8~13.0 | 157~222 | 12.6~15.2 |
| 1 MiB | 138~142 | 205~212 | 346~408 | 198~227 |

- `WriteProcessMemory`는 크기와 상관없이 약 0.2 ms가 더 든다. 그 아래의 `NtWriteVirtualMemory`에는 이 비용이 없지만, Microsoft가 안정된 API로 문서에 적은 함수인지 확인해야 한다.
- 문서에 있는 기능만 쓰는 길도 있다. 앱 프로세스의 호스트 쪽 스레드를 깨워 공유 자리의 4 KiB를 옮기게 하고 답을 받는 데 11~17 µs다. 시스템 콜을 넘긴 스레드가 돌아가는 길에 스스로 옮기면 깨우는 비용이 없다(재지 않음).

**커널에 넣을 때의 모양(안이고, 시험하지 않았다).**

- 쪽마다 사는 곳이 하나다. 앱 하나만 쓰는 쪽은 앱 프로세스에, 여럿이 쓰는 쪽(공유 메모리, 파일 매핑, `fork` 뒤의 쪽)은 풀에 있다.
- 시스템 콜의 복사(`copy_to_user` 등)는 앱 프로세스의 쪽에 바로 한다.
- 커널이 그 밖의 길로 만질 때(쓰기 시 복사, futex의 원자 연산, 프로세스 사이의 공유)는 쪽을 풀로 옮긴 뒤 한다. 원자 연산은 다른 프로세스의 메모리에 할 수 없기 때문이다.
- 먼저 알아야 할 것: 쪽을 옮기는 일이 실제 앱에서 얼마나 잦은지, 커널 소스를 고치지 않고 `arch/`만으로 모든 길을 잡을 수 있는지, 암호를 푼 파일의 쪽을 커널의 페이지 캐시가 앱 프로세스에 둘 수 있는지.

## R126. 공유 섹션 하나로 된 풀은 커질수록 메모리를 놓는 비용이 커지고, 커널이 앱의 쪽을 만지는 순간은 호스트가 잡을 수 있다 (2026-12-16)

질문: 앱의 쪽을 앱 프로세스에 둘 때(PROJECT Q33), 커널 소스를 고치지 않고 커널이 그 쪽을 만지는 모든 길을 잡을 수 있는가. 쪽을 놓는 비용은 얼마인가.

답: **호스트에서는 잡을 수 있다. 비용은 쪽 하나에 약 6 µs다. 그리고 지금의 풀은 크기에 비례해 놓는 비용이 커져서, 앱의 메모리를 앱 프로세스로 옮겨야 할 이유가 하나 더 있다.** 커널에 넣어 시험한 것은 아니다.

환경: 소유자 PC(Core Ultra 7 155H, Windows 11 Pro 빌드 26300, 다른 프로그램이 도는 상태), Rust 1파일 프로그램, 최적화 빌드. 두 번씩 쟀다.

**메모리를 놓는 비용.** 지금의 풀은 페이징 파일 섹션 하나이고, 커널이 놓은 64 KiB마다 `DiscardVirtualMemory`를 부른다(PR 1673). 이 호출의 시간은 놓는 크기가 아니라 커밋한 섹션의 크기를 따른다.

| 64 KiB를 놓는 방법 | 호출 한 번 |
| --- | --- |
| 섹션 하나, 커밋 16 MiB | 63~66 µs |
| 섹션 하나, 커밋 64 MiB(지금의 시험) | 233~269 µs |
| 섹션 하나, 커밋 256 MiB | 1.5~5.2 ms |
| 섹션 하나, 커밋 1 GiB | 15~20 ms |
| 섹션 하나, 커밋 2 GiB | 31 ms |
| 1~4 MiB 섹션 여럿으로 나눔(모두 256 MiB) | 19~31 µs |
| 프로세스 자신의 메모리(`VirtualAlloc`)를 `MEM_DECOMMIT` | 8~9 µs (4 KiB면 1.4~1.5 µs) |

- 만진 양과는 상관없다. 커밋 1 GiB에 16 MiB만 만져도 같다. 프로세스 자신의 메모리도 `DiscardVirtualMemory`로 놓으면 느리다(1 GiB에서 14~17 ms).
- 어디서 왔는가: PR 1673(97fac16be)이 이 호출을 넣었다. R108이 호출의 비용을 재지 않았다고 적었고, R119의 비용 측정은 풀이 64 MiB일 때만 했다. 처음부터 있던 결함이고, 풀이 작아 드러나지 않았다.
- Android는 수 GiB의 풀이 필요하므로 이대로는 쓸 수 없다. 1 GiB 풀에서 앱이 100 MiB를 놓으면 호출이 1,600번이고 24초가 넘는다(계산).
- 이미 작업 집합에서 빠진 쪽은 `DiscardVirtualMemory`를 불러도 내용이 남았다. 커널 프로세스의 쪽을 Windows가 먼저 내보냈으면 그 호출로 돌려주지 못할 수 있다.
- `MEM_DECOMMIT`은 커밋 양도 줄인다(R125). 섹션은 닫을 때까지 줄지 않는다(R108).

**커널이 만지는 순간을 잡기.** 앱 프로세스에 사는 쪽의 풀 자리를 접근 금지(`PAGE_NOACCESS`)로 둔다. 커널 쪽 스레드가 그 자리를 만지면 예외 처리기가 `ReadProcessMemory`로 앱 프로세스의 내용을 가져와 채우고, 접근을 연 뒤 같은 명령을 다시 하게 한다. 어느 코드가 만졌든 같은 길이다.

| 한 쪽(4 KiB)에 | µs |
| --- | --- |
| 접근 금지로 바꾸기 | 1.1~1.2 (16쪽씩이면 쪽마다 0.03~0.05) |
| 접근 열기 | 0.4 |
| 예외를 받고 접근만 열기 | 3.0~3.3 |
| 예외를 받고 내용까지 가져오기 | 5.4~6.0 |
| 같은 일을 스레드 4개가 동시에 | 9.0~9.4 |
| 같은 일을 스레드 8개가 동시에 | 17~18 |

- 가져온 내용은 쪽 32,768개를 여섯 번씩 견줘 모두 맞았다.
- 문서에 있는 Windows 기능만 쓴다(`NtWriteVirtualMemory`가 필요 없다).
- 스레드가 늘수록 비싸진다. 한 프로세스의 주소 공간을 바꾸는 일이 서로 기다리기 때문으로 본다(확인하지 않음).

**설계에 주는 뜻.**

- 앱만 쓰는 쪽은 앱 프로세스의 `VirtualAlloc` 메모리에 둔다. 작업 관리자에 앱의 몫으로 보이고(R125), 놓을 때 싸고, 커밋도 준다.
- 자주 쓰는 길(`copy_to_user` 등)은 `hold_page`에서 바로 처리하고, 나머지 길은 접근 금지와 예외가 받친다. 그래서 커널 소스를 고치지 않아도 된다.
- 여럿이 함께 쓰는 쪽만 섹션에 남고, 그 섹션은 작게 나눈다.
- 아직 모르는 것: 처리기가 쪽을 옮기는 동안 앱의 다른 스레드가 그 쪽을 쓰지 못하게 격리 칸에서 먼저 떼야 한다. 커널이 잠금을 쥔 채 만진 때에도 이것이 멈추지 않고 되는지, 실제로 얼마나 자주 옮기는지는 커널에 넣어 봐야 안다.

## R127. 앱만 쓰는 쪽은 앱 프로세스에 두고 돈다, 그리고 메모리를 놓는 비용은 풀의 크기와 상관없게 됐다 (2026-12-16)

질문: R126의 설계를 진짜 커널에 넣어도 되는가. 얼마나 느려지는가. 풀이 클수록 놓는 비용이 커지는 문제는 어떻게 고치는가.

답: **된다. 커널 시험이 모두 통과하고, 쪽을 쓰고 놓는 시간은 재는 오차 안에서 같다. 프로세스가 나눠 쓰게 된 쪽은 처음 한 번 가져오는 비용이 든다. 놓는 비용은 64 KiB에 약 22 µs로 일정해졌다.**

환경: 소유자 PC(Core Ultra 7 155H, Windows 11 Pro 빌드 26300, 다른 프로그램이 도는 상태), CI가 만든 커널(PR 1700은 시험 49621146385, PR 1702는 49623859902), 최적화 빌드, 프로세서 4개.

**어떻게 했는가.** 예외 처리기는 쓰지 않았다(R126의 설계와 다른 점). 커널 소스를 읽어 보니, 지금 설정에서 커널이 앱의 쪽을 만지는 길은 모두 `arch/`가 이미 받는 곳을 지난다.

| 커널이 쪽을 만지는 길 | 받는 곳 |
| --- | --- |
| 사용자 메모리 복사, futex | `hold_page` |
| 쪽을 붙잡아 나중에 읽고 쓰기(`process_vm_readv`, 디버거, 코어 덤프, 파이프) | `flush_anon_page` |
| 쪽 전체 복사(공유하던 쪽에 쓰기, 쪽 옮기기) | `copy_page` |
| 쪽 놓기 | `arch_free_page` |

- 쪽마다 주인을 적는 표가 있다. 커널은 호출 없이 읽는다. 커널이 앱에 주려고 0으로 채울 쪽은 채우지 않고 "새 쪽"이라고 적기만 하고, 앱에 붙일 때 호스트가 그 앱의 메모리로 준다. 그래서 풀의 메모리를 한 번도 쓰지 않는다.
- 커널이 만지거나 다른 프로세스에도 붙이면 내용을 풀로 가져오고, 그 뒤로는 풀에 남는다. fork 자체는 아무것도 복사하지 않는다.
- 디버그 빌드는 앱에 있는 쪽의 풀 자리를 접근 금지로 둔다. 빠뜨린 길이 있으면 틀린 내용을 읽는 대신 바로 멈춘다. CI와 이 PC에서 멈추지 않았다.
- 스왑, KSM, userfaultfd는 다른 길로 쪽을 읽는다. 지금은 모두 꺼져 있고, 켜면 빌드가 멈추게 했다. Android의 ART는 userfaultfd를 쓰므로 켜기 전에 이 길을 처리해야 한다.

**비용.** 같은 날 같은 PC에서 번갈아 쟀다.

| 시험 | 옮기기 전 | PR 1700 | PR 1702 |
| --- | --- | --- | --- |
| 쪽 하나를 붙이고 쓰고 놓기 | 229~301 µs | 279~299 µs | 238~282 µs |
| fork한 프로세스가 부모의 쪽 하나를 읽기 | 6.1~10.4 µs | 57~75 µs | 23~33 µs |
| 프로세스를 만들고 끝내고 기다리기 | 22.6~25.3 ms | 25.2~26.4 ms | 23.9~25.1 ms |
| 시스템 콜 | 6.1~10.1 µs | 7.4~8.9 µs | 6.3~8.2 µs |

- 가져오기는 처음에 한 번 0.5 ms쯤 걸렸다. 자고 있는 관리 스레드를 깨우고, 쪽마다 따로 떼고 붙였기 때문이다. PR 1702는 이어진 쪽을 한 번에 가져오고, 시스템 콜을 부른 스레드가 커널을 기다리고 있으면 그 스레드에게 시킨다. 게스트 프로세스 안에서 쪽 하나를 옮기는 데 70 µs, 열여섯 쪽이면 150 µs다.
- 같은 날 이른 시각에는 쪽 하나를 쓰고 놓는 시간이 190~215 µs였다. PC의 상태에 따라 이만큼 달라지므로 위 표는 이어서 잰 값만 견준다.

**놓는 비용.** R126은 시간이 커밋한 섹션의 크기를 따른다고 적었는데, 정확히는 **놓는 자리부터 뒤로 같은 접근 권한으로 끊기지 않고 이어진 커밋 구간의 길이**를 따른다. 같은 64 MiB를 커밋해도 64 KiB씩 흩어 놓으면 호출 하나가 약 20 µs다. 그래서 놓는 동안만 바로 뒤의 한 쪽에 다른 권한(읽고 쓰기는 그대로 된다)을 주면 구간이 끊긴다(PR 1701).

| 풀(모두 커밋) | 그대로 | 뒤의 한 쪽을 끊고 |
| --- | --- | --- |
| 64 MiB | 628~864 µs | 18~21 µs |
| 256 MiB | 3.0~3.2 ms | 23~24 µs |
| 1 GiB | 11~12 ms | 24 µs |
| 2 GiB | 23~24 ms | 22~25 µs |

- 놓은 쪽은 모두 작업 집합에서 빠지고 0으로 읽혔다.
- 예약만 하고 만질 때 커밋하는 방법도 쟀다: 예외에서 64 KiB를 커밋하는 데 5~7 µs. 풀 전체를 시작할 때 커밋하지 않게 하는 데 쓴다(R128).

**아직 모르는 것.**

- 풀은 시작할 때 전부 커밋한다. 앱의 쪽이 풀을 쓰지 않아도 커밋 양은 풀 크기만큼 잡힌다. (그 뒤 R128에서 고쳤다.)
- 복사로 생긴 쪽(공유하던 쪽에 쓴 것, 파일을 개인 매핑해 쓴 것)과 커널이 한 번이라도 만진 쪽은 풀에 남아 앱의 몫으로 보이지 않는다. 실제 앱에서 그 비율은 재지 않았다.
- 이미 작업 집합에서 빠진 쪽을 놓을 때 내용이 남는 문제(R126)는 그대로다.

## R128. 커널의 메모리를 만질 때 커밋한다 (2026-12-16)

질문: 풀을 시작할 때 전부 커밋하지 않을 수 있는가. Windows는 커밋한 양을 PC 전체의 한도에서 빼므로, Android에 필요한 크기의 풀을 통째로 커밋하면 쓰지 않아도 다른 프로그램의 몫이 줄어든다.

답: **된다. 커널 시험을 마쳤을 때 16 GiB 풀이 16 GiB 대신 0.29 GiB를 커밋했다. 시험의 시간은 재는 오차 안에서 같다**(PR 1704).

환경: 소유자 PC(Core Ultra 7 155H, Windows 11 Pro 빌드 26300), 커널은 시험 49623859902가 만든 것, 최적화 빌드, 프로세서 4개, 크기마다 두 번. 값은 커널 시험이 끝난 때에 커밋되어 있던 양이다.

| 풀 | 시작할 때 전부 | 만질 때 | 예외가 난 횟수 |
| --- | --- | --- | --- |
| 64 MiB | 64 MiB | 38~39 MiB(따로 잰 두 번은 33, 35 MiB) | 384~502 |
| 1 GiB | 1 GiB | 49~54 MiB | 433~504 |
| 4 GiB | 4 GiB | 97~106 MiB | 522~658 |
| 16 GiB | 16 GiB | 287~297 MiB | 855~1028 |

- 큰 풀에서 남는 양의 대부분은 커널이 쪽마다 두는 기록(`struct page`)이다.
- 이것은 커밋한 양이지 쓰는 메모리가 아니다. 쓰는 메모리는 전에도 만진 만큼이었다.

**어떻게 했는가.** 커널이나 호스트의 코드가 아직 없는 자리를 읽거나 쓰면, 커널의 폴트를 받던 처리기가 그 64 KiB를 커밋하고 같은 명령을 다시 하게 한다. 커널 코드는 고치지 않았다. 예외로 답할 수 없는 세 곳은 먼저 커밋한다: 호스트의 호출이 커널 메모리에 직접 쓰는 자리(파일 읽기, 목록, 난수), 커널이 자기 메모리를 두 번째로 보이는 창(`vmalloc`), 게스트 프로세스에 주는 쪽.

**커널 스택.** Windows는 예외를 그 스레드의 스택에 적으므로 두 가지를 확인했다.

- 스택 자체가 커밋되어 있어야 한다. 스택은 16 KiB이고 그 크기로 정렬되어 늘 64 KiB 조각 하나 안에 있으며, 커널은 새 스택으로 옮겨 가기 전에 거기에 먼저 쓴다.
- 예외를 처리하는 데 2.6~2.9 KiB를 쓴다(처리기에 들어올 때까지. 커밋하는 호출은 따로 재지 않았다). 예외가 난 자리에는 모두 14 KiB 넘게 남아 있었다. AVX-512가 있는 프로세서는 저장할 레지스터가 더 커서 더 쓴다(재지 않았다).

**바꿀 수 없는 것.** 섹션의 뷰는 커밋을 되돌릴 수 없다. 그래서 커밋 양은 가장 많이 쓴 때의 양에 머문다(메모리 자체는 돌아간다). PC에 더 줄 것이 없으면 만지는 순간 커널이 폴트로 끝난다. 전에는 시작하지 못했다.

**아직 모르는 것.** Android의 드라이버와 파일 시스템처럼 호출이 깊은 코드에서 예외가 날 때 스택이 얼마나 남는지. B6에서 Android를 띄울 때 다시 잰다.

## R129. `getuid`와 `gettid`를 격리 칸 안에서 답하면 얼마나 빨라지는가 (2026-12-16)

질문: 커널이 이미 아는 값을 그대로 돌려주는 호출을 격리 칸 안에서 끝낼 수 있는가. 얼마나 빨라지는가.

답: **된다. 호출 하나가 5.0~6.1 µs에서 0.04 µs가 된다. 다만 그 호출은 커널 프로세스에 닿지 않으므로 FR-48의 수용 기준과 부딪친다. 만들지 않았다. 소유자가 2026-12-16에 정했다: 지금은 그대로 두고, 새 구조에서 Android가 뜨면 실제 앱으로 재고 다시 정한다**(PROJECT "먼저 잴 것과 남은 측정").

환경: 소유자 PC(Core Ultra 7 155H, Windows 11 Pro 빌드 26300, 다른 프로그램이 도는 상태), 최적화 빌드, 세 번. 시스템 콜 목적지에 번호가 `gettid`이면 값을 바로 돌려주고 아니면 전처럼 나가는 명령 네 개를 임시로 넣어 쟀다. 코드는 남기지 않았다.

| 호출 | 걸린 시간 | 격리 칸을 나간 횟수 |
| --- | --- | --- |
| 칸 안에서 답함 | 0.036~0.045 µs | 0 |
| 전처럼 나갔다 옴(커널 프로세스로 넘기는 시간은 뺀 값) | 5.0~6.1 µs | 호출마다 1 |

- **몫:** R103에서 `getuid`와 `gettid`는 앱을 띄우고 쓰는 40초 동안 초당 2,511번, 전체의 9.7%였다. 5 µs씩이면 초당 약 13 ms, CPU 한 개의 1.3%다. 앱을 띄우는 동안(초당 1.4만~14만 번)에 몫이 같다면 초당 7~70 ms다.
- **재지 않은 것:** 시험은 모든 스레드에 같은 값을 돌려줬다. 실제로는 스레드마다 자기 번호를 찾아야 하므로 명령이 몇 개 더 든다.
- **만든다면 지킬 것:** 디버거나 추적이 그 호출을 보고 있거나 seccomp 필터가 있으면 커널로 보낸다. uid가 바뀌면 그 프로세스가 다음 명령을 돌리기 전에 값도 바꾼다.

## R130. Android의 `init`을 새 구조의 커널에서 띄우려면 커널에 무엇이 더 있어야 하는가 (2026-12-16)

질문: 새 구조의 커널은 `tinyconfig`에서 시작해 시험 프로그램에 필요한 것만 켰다. Android가 요구하는 것 가운데 무엇이 없고, 그중 설정만으로 되지 않고 `arch/hosted`의 코드가 필요한 것은 무엇인가.

답: **공식 요구 목록에서 약 250개가 없다. 대부분은 설정만 켜면 되고, `arch/`의 코드가 필요한 것은 seccomp 필터(만들었다)와 BPF의 JIT(해석기로 대신한다)다. 시스템 이미지를 보일 블록 장치는 새로 만든다.**

**방법:** AOSP `kernel/configs`의 `android17-release`(커밋 553fd8d03)에서 `b/android-6.12/android-base.config`를 받아, CI가 만든 커널(실행 49643061018)의 `.config`와 견주었다. 같은 브랜치의 `c/android-6.18` 목록은 비어 있어, 채워진 것 가운데 가장 새 것을 썼다.

| 묶음 | 예 | 할 일 |
| --- | --- | --- |
| 프로그램이 바로 쓰는 것 | `epoll`, `memfd`, `madvise`, seccomp, cgroup, 네임스페이스 | 켰다(PR 1711) |
| 디스크와 파일 시스템 | EROFS, ext4, FUSE, dm, fscrypt, fs-verity | 호스트의 이미지 파일을 보이는 블록 장치를 만든다 |
| SELinux | SELinux, audit | `INET`이 있어야 켜진다 |
| 네트워크 | IPv4와 IPv6, netfilter, TUN | 설정. 실제 통신은 호스트 소켓으로 한다(B6) |

- **seccomp:** 필터는 디버거 다음에 묻고(x86-64와 같다), 필터가 늘 허락하는 호출은 커널이 기억해 필터를 돌리지 않는다. 필터는 호출한 자리를 물을 수 있으므로, 그 주소를 시스템 콜과 함께 넘긴다. 이미 하던 레지스터 읽기에 하나를 더한 것이라 왕복이 늘지 않는다.
- **BPF:** `BPF_JIT_ALWAYS_ON`이 요구 목록에 있지만 `arch/hosted`에는 JIT가 없어 해석기로 돈다. Android의 `bpfloader`가 이것을 받아들이는지는 아직 모른다. (받아들이지 않는다. R131)
- **시간:** 첫 묶음을 켜기 전과 뒤의 커널을 번갈아 열 번씩 돌린 중앙값이다(소유자 PC, 다른 프로그램이 도는 상태, 최적화 빌드, `maxcpus=4`). 시스템 콜 7.7 → 7.0 µs, 쪽 하나 247 → 240 µs, 프로세스 하나 24.9 → 26.8 ms. 흔들림 안에 있다. 커널 이미지는 5.1 MB에서 6.4 MB가 됐다.
- **시스템 이미지의 길(아직 만들지 않음):** EROFS를 파일 위에 바로 올리면(`EROFS_FS_BACKED_BY_FILE`) 커널이 자기 캐시에 한 벌을 더 둔다. 캐시를 하나로 두려면(FR-51) 블록 장치가 DAX를 주고 EROFS가 압축 없는 이미지를 `dax`로 마운트해, R116의 길로 호스트 파일의 쪽을 바로 쓰게 한다.
- **목록에서 켜지 않을 것:** swap은 앱의 쪽을 커널이 바로 읽는 길이라 지금 빌드를 멈추게 해 두었고, 새 구조에서는 호스트가 메모리를 내보내므로 필요 없다. Android의 ART가 쓰는 userfaultfd는 쪽을 가져오는 길을 만든 뒤에 켰다(PR 1739, R134).

## R131. 새 구조의 커널에서 Android의 `init`은 어디까지 가고, 무엇이 막았는가 (2026-12-16)

질문: 고른 옵션(R130)과 호스트 파일 디스크로 Android 17 이미지를 띄우면 어디까지 가는가.

답: **부팅을 끝까지 마친다. `sys.boot_completed=1`이 커널 시작 37.0초 뒤에 나왔다(프로세서 12개, 한 번 잰 값). 화면은 아직 없다: 이미지의 그래픽 프로그램이 vsock으로 호스트의 렌더러를 찾는데 새 구조에는 vsock이 없다.**

**방법:** CI가 만든 Android용 커널(`core-kernel-android-image`)을 소유자 PC(Core Ultra 7 155H, Windows 11 26300)에서 `dsx-process-kernel`로 띄웠다. 이미지는 배포하는 Android 17 x86_64 시스템 이미지의 사본이고 커널 메모리 8 GiB, 프로세서 4~12개다. 사본에서 바꾼 것: dm-verity 확인을 끄고, 서비스가 죽을 때 다른 서비스를 다시 켜는 줄(`onrestart`)을 주석으로 막고, 조명 HAL을 숨기고, Vulkan은 이미지에 든 CPU 구현을 쓴다. `/data`는 호스트의 파일 하나에 든 ext4다. 제품의 모양이 아니다(`/data`의 모양은 PROJECT Q21).

| 막힌 곳 | 원인 | 고친 것 |
| --- | --- | --- |
| 첫 파일들 | 커널이 gzip 묶음과 끝에 붙은 bootconfig를 읽지 못했다 | PR 1719, 1720 |
| SELinux 시작 | 커널에 들어 있었지만, 켤 보안 모듈의 목록에 없었다 | PR 1721 |
| 두 번째 단계에서 커널이 말없이 멈춤 | percpu 창의 쪽을 다시 알릴 때 호스트가 그 쪽을 잠깐 걷었고, 그 순간 쓰던 프로세서가 죽었다(011a6736a부터). 죽은 프로세서를 알리지도 않았다(165e2ae1b부터) | PR 1722 |
| 장치와 옵션 | `/dev/hw_random`, 쓸 수 있는 디스크, cgroup v1 cpuset 등 | PR 1722 |
| `bpfloader` 1 | 컴파일된 BPF가 아니면 부팅을 멈춘다("Kernel eBPF JIT failure"). 해석기로는 안 된다 | x86-64 컴파일러, PR 1724 |
| `bpfloader` 2 | 커널이 정렬되지 않은 패킷 읽기를 거부했다(`HAVE_EFFICIENT_UNALIGNED_ACCESS`가 없었다, dfe6c57a4부터) | PR 1726 |
| 그래픽 메모리 할당기 | DRM 카드(`/dev/dri`)가 없다 | 커널 메모리로만 된 카드(`DRM_VKMS`)를 켰다, PR 1729, 1730 |
| 시각 | 게스트 시각이 1970년에서 시작해 인증서와 로그가 어긋난다 | 호스트 시각에서 시작한다, PR 1732 |
| BPF `ENOMEM` | 커널이 미룬 일(`irq_work`)을 다음 틱에야 해서 할당이 따라오지 못했다 | 바로 한다, PR 1732 |
| 여러 프로세스가 함께 느려짐 | 쪽마다 하이퍼바이저에 따로 붙였다 | 페이지 표, R132 |
| `system_server`의 재시작 | BPF tracepoint 프로그램이 실리지 않는다 | perf 이벤트와 uprobe, PR 1734 |
| 부팅 뒤 `system_server`가 계속 느림 | 게스트 프로세스 하나를 기다리는 동안 다른 프로세스가 멈췄다 | 잠금을 나눴다, R132, PR 1734 |

- **큰 예약과 커널 메모리:** `dex2oat64`는 주소 1 GiB를 한 번에 예약한다. 커널은 제 메모리 전체보다 큰 예약을 거절하므로 커널 메모리를 1 GiB로 두면 실패한다. 풀은 만질 때만 호스트 메모리를 쓰므로 8 GiB로 두어도 그만큼 쓰지 않는다. 게스트에 얼마를 줄지 정할 때 이것을 따른다.
- **첫 부팅의 컴파일:** `odsign` 단계에서 ART가 시스템 코드를 컴파일한다. 첫 부팅에 317초, 두 번째부터 1.3초다. `/data`의 파일은 6 GiB로 보이지만 첫 포맷 뒤 호스트 디스크를 77 MiB만 쓴다.
- **BPF:** 커널의 자체 시험 1,053개가 모두 통과하고 1,041개가 모두 컴파일된 코드로 돈다(나머지는 컴파일할 것이 없다). 꼬리 호출 10개도 같다. Android 이미지의 테더링 프로그램 34개와 `netd`의 프로그램 50개를 시험 프로그램으로 직접 실어 모두 받아들여지는 것을 보았다. 함수를 콜백으로 넘기는 DSCP 프로그램 하나는 그 시험 프로그램이 다루지 못해 보지 않았다.
- **커널 매핑의 경합:** BPF 시험을 여섯 개씩 나란히 150번 돌리자 15번이 "touched memory it may not"으로 끝났다. 커널이 걷은 매핑을 알릴 때 비었다고 읽은 주소를 다른 프로세서가 그 사이에 쓰기 시작하면, 호스트가 방금 보인 쪽을 감췄다. 커널 매핑을 호스트에 보이기 시작한 011a6736a부터 있었다. PR 1728에서 읽기와 감추기를 한 잠금 안에 묶었다.
- **지운 블록:** 쓰는 디스크가 discard를 받아 호스트 파일의 구멍으로 만든다(PR 1727, NFR-9). 한 번에 돌려주는 단위는 NTFS에서 64 KiB다.
- **새 프로세서의 예외 기록:** GitHub의 새 Intel 러너(AMX가 있다)에서 커널이 시작하다 멈췄다. Windows는 폴트를 스레드의 스택에 기록하는데, AMX의 레지스터까지 10 KiB가 넘어 16 KiB인 커널 스택을 넘쳐 이웃 작업의 스택을 덮었다(cbd41bdff부터). PR 1732에서 커널이 쓸 메모리를 만지기 전에 준비해 이 폴트를 없앴다.
- **컨테이너 여럿:** 공유 폴더를 쓸 수 있는 목록을 통째로 읽고 쓰므로, 커널 둘이 동시에 시작하거나 끝나면 서로의 것을 지웠다(f8c0b8cfa부터, PR 1732에서 차례대로 하게 했다).
- **토큰 시험의 10초 초과:** CI에서 300번에 한 번쯤 나왔다. 커널은 스레드 넷을 줄곧 함께 돌리고 있었고, 호스트의 프로세서가 모자라 토큰 한 번 넘기는 데 약 1 ms가 걸렸다. 커널의 결함이 아니므로 시험의 바퀴 수를 1만에서 1천으로 줄였다.
- **이미지에서 바꿀 것:** `dsa-hwcomposer`와 `dsa_channeld`는 vsock으로 호스트를 찾는다. 새 구조에는 vsock이 없으므로 5초마다 다시 시작한다. 조명 HAL, `traced`의 중계, adb의 vsock도 같다. 새 구조의 전송(SPEC PR-1)과 함께 바꾼다.
- **`dsa-hostd`가 띄운 부팅:** 설정에 `kernel_process`를 적으면 서비스가 VM 대신 커널 프로세스를 컨테이너 안에 띄운다. 같은 이미지가 같은 PC에서 부팅을 끝냈고(59.6초), 로컬 API로 끄면 커널 프로세스가 끝난다. 앞의 37.0초와의 차이 가운데 24초는 이미지의 제어 데몬이 vsock으로 KeyMint 루트 키를 기다리다 포기한 시간이다. 새 전송을 쓰는 이미지에서 다시 잰다.
- **화면 말고 남은 오류:** `OomConnection`(memevents)과 `UprobeStatsBpfLoad`의 초기화 실패, `gpu_mem_total` tracepoint 없음, wlan 없음, `/proc/kallsyms` 없음, io_uring 실패, KeyguardDrawn과 WebView relro의 시간 초과.
- **남은 것:** perf 이벤트와 uprobe, FUSE BPF, incremental-fs, multicast routing은 커널에 들어갔다(PR 1734). 커널 BTF(`dmabufIter`), `/sys/kernel/mm/cma`, cpufreq의 `time_in_state`는 없다.

## R132. 쪽마다 하이퍼바이저에 붙이면 프로세스가 클수록 느려지고, 페이지 표로 두면 일정하다 (2026-12-16)

질문: Android에서 `system_server`의 스레드 하나가 변경을 적용하는 데 22초가 걸리고 그동안 다른 프로세스가 멈췄다. 왜이고, 어떻게 없애는가.

답: **WHP(Windows의 하이퍼바이저 API)는 한 조각을 더 붙일 때마다 이미 붙은 조각을 훑는다. 그래서 비용이 조각 수를 따라 커진다. 호스트 메모리는 2 MiB 덩어리로 붙이고, 어느 쪽이 어디에 보이는지는 격리 칸 안에서 프로세서가 걷는 4단계 페이지 표에 적으면 쪽 수와 상관없어진다.**

**방법:** 소유자 PC(Core Ultra 7 155H, Windows 11 26300)에서 쪽을 5천~6만 개 붙인 격리 칸으로 쪽 하나의 비용을 쟀다(최적화 빌드).

| 잰 것 | 전 | 뒤 |
| --- | --- | --- |
| 쪽 하나 붙이기, 쪽 5천 / 3만 / 6만 개일 때 | 34 µs / 0.6 ms / 최대 5 ms | 셋 다 5.5~7.7 µs |
| 쪽 하나 떼기 | 붙이기와 같은 꼴로 커진다 | 풀의 쪽 약 4 µs, 앱의 쪽 0.4~0.9 µs |
| 쪽 6만 개 비우기 | 재지 않음 | 풀의 쪽 170 ms, 앱의 쪽 39 ms |
| 시험 커널: 쪽 하나를 받아 쓰고 놓기 | 175~209 µs | 60~67 µs |
| 시험 커널: 물려받은 쪽 읽기 | 25~28 µs | 11~17 µs |

- **덩어리의 크기:** 한 번 붙이는 비용은 16 KiB 21 µs, 64 KiB 24 µs, 256 KiB 30 µs, 1 MiB 67 µs, 2 MiB 123 µs, 64 MiB 1 ms다. 파일의 쪽은 64 KiB씩 붙인다(호스트가 파일을 보이는 단위).
- **격리(FR-52):** 덩어리를 통째로 붙여도 앱 코드는 준 쪽만 닿는다. 페이지 표는 호스트가 쓰고, 표와 주지 않은 쪽에 이르는 게스트 주소가 없다. 시험이 이것을 확인한다.
- **바꾸기와 거두기:** 쪽은 한 번의 쓰기로 바뀌므로 다른 스레드가 빈 순간을 보지 않는다. 거둔 쪽은 변경 한 묶음에 한 번, 도는 스레드에게 잊게 한 뒤에야 다른 데 쓴다.
- **언제부터:** 격리 칸의 주소 공간이 쪽을 하나씩 붙이기 시작했을 때부터다. 쪽이 적은 시험 프로그램에서는 드러나지 않았다.
- **잠금:** 커널 쪽의 잠금 하나가 모든 게스트 프로세스를 함께 세우기도 했다. 프로세스 하나를 만드는 동안(약 20 ms) 다른 프로세스가 돌지 못했다: 프로세스 셋을 만드는 동안 다른 프로세스의 호출이 2번만 끝났다(cbb57fbe2부터). 공간과 스레드마다 잠금을 나누자 같은 시험이 300번을 넘긴다. Android에서 `surfaceflinger`가 시작되는 시각은 10.4초에서 6.9초가 됐다(각각 한 번).
- 병합: PR 1733, PR 1734.

## R133. 앱의 호스트 프로세스가 연 소켓을 커널 프로세스가 쓸 수 있는가 (2026-12-16)

질문: SPEC FR-28은 앱의 연결이 호스트에서 그 앱의 것으로 보여야 한다고 한다. 그런데 무엇을 보내고 받을지는 커널 프로세스가 정한다. 소켓을 앱의 프로세스가 열고 커널 프로세스가 쓰는 것이 Windows에서 되는가.

답: **된다. 자식 프로세스가 연 소켓의 핸들을 부모가 `DuplicateHandle`로 가져와 보내고 받을 수 있다. Windows가 보이는 연결의 소유 프로세스는 소켓을 연 자식이다.**

**방법:** 소유자 PC(Windows 11 26300)에서 자식이 소켓을 열고, 부모가 핸들을 복사해 쓰는 작은 프로그램으로 보았다. 소유 프로세스는 `GetExtendedTcpTable`과 `GetExtendedUdpTable`로 읽었다.

- TCP는 자식이 연결까지 한 소켓으로, UDP는 자식이 열기만 한 소켓과 포트까지 잡은 소켓으로 보았다. 셋 다 부모가 보내고 받았다.
- 자식이 끝난 뒤에도 부모의 핸들로 계속 보내고 받는다.
- 그래서 네트워크 데이터는 앱의 프로세스를 거치지 않아도 된다. 앱의 프로세스는 소켓을 여는 일만 한다.

## R134. 새 구조에서 Android가 부팅하는 시간과 메모리 (2026-12-16)

질문: 커널에 `userfaultfd`가 있으면 첫 부팅이 얼마나 줄고, 무엇이 남는가.

답: **첫 부팅은 약 144초에서 87초로, 그다음 부팅은 약 30초다. ART는 이제 시스템 코드를 다시 컴파일하지 않는다.**

**방법:** 소유자 PC(Core Ultra 7 155H, Windows 11 26300)에서 시험용 `dsa-hostd`가 컨테이너 안에 띄웠다. 커널은 CI 실행 49759157258, 이미지는 49754752150의 Android 17 x86_64이고 R131처럼 조금 바꾼 사본이다(그래픽은 이제 PC의 렌더러를 쓴다). 시작을 누른 때부터 상태가 `Active`가 될 때까지이고 한 번씩 잰 값이다.

| 부팅 | 시간 |
| --- | --- |
| 첫 부팅, `userfaultfd` 없음 | 약 144초(그 가운데 54초가 ART의 시스템 코드 컴파일) |
| 첫 부팅, 있음 | 약 87초 |
| 그다음 부팅, 장치 포트를 열지 않은 시험 프로그램 | 41초 |
| 그다음 부팅, 센서, 소리, 영상, 카메라 포트까지 연 것 | 30초 |

- **왜 다시 컴파일했나:** 이미지의 코드는 `userfaultfd`를 쓰는 쓰레기 수집기에 맞춰 컴파일되어 있다. 커널에 그것이 없으면 ART가 다른 수집기를 고르고 코드를 버린다. 앱 104개가 모두 `verify`였고, 지금은 이미지가 `speed`로 컴파일해 둔 13개가 그대로 쓰인다.
- **첫 부팅에 남은 것:** 24초는 다른 파티션에 있는 앱 코드를 `/data`로 복사하는 일(`cppreopts`)이다. 약 18초는 APEX 안의 앱들을 검사하는 일(`dex2oat64`, `verify`)이다.
- **장치 포트를 열지 않았을 때의 11초:** 센서 HAL은 호스트를 20초까지 기다리고 `system_server`가 그것을 기다린다. 창 관리자가 포트를 열면 기다리지 않는다.
- **메모리(부팅 직후, 앱 창 없음):** 프로세스들만의 메모리(개인 워킹 셋)는 게스트 프로세스 93개의 합 349 MiB와 커널 프로세스 100 MiB다. 게스트가 세는 익명 메모리는 376 MiB이고 파일 캐시는 122 MiB다. 함께 쓰는 쪽을 한 번만 센 합은 재지 않았다.
- **커밋:** 게스트 프로세스들이 호스트에 예약한 양(커밋)은 1.9 GiB로, 쓰는 양보다 훨씬 크다. 프로세스 하나에 보통 19 MiB이고 그 가운데 쓰는 것은 2.3 MiB다. RAM은 아니지만 호스트의 커밋 한도를 쓴다. 무엇이 예약하는지는 R135에 있다.
- **adb:** 셸 8개를 함께 쓸 수 있고, 올리기는 78~116 MB/s, 내려받기는 85 MB/s다.

## R135. 새 구조의 Android가 쓰는 램에서 프로세스 목록에 안 보이는 몫 (2026-12-16)

질문: 시험용 Android를 끄면 PC의 쓸 수 있는 램이 약 2.4 GiB 늘어난다. 프로세스들의 개인 워킹 셋과 게스트 메모리로 설명되는 것보다 훨씬 많다. 나머지는 어디에 있는가.

답: **게스트 프로세스마다 드는 호스트의 비용이다. 가장 쉽게 없앨 수 있던 것은 스레드마다 하나씩 만들던 가상 프로세서였고, 나머지는 프로세스마다의 고정 비용과 페이지 표다.**

**방법:** 소유자 PC(Core Ultra 7 155H, Windows 11 26300). 작은 프로그램을 20~40개 띄워 각각 격리 칸(파티션)을 하나 만들게 하고, 앞뒤의 `Available`과 커밋 차이를 개수로 나눴다. 다른 프로그램도 도는 PC라 한 번의 값은 1~3 MiB까지 흔들린다. Android는 앱 창 없이 Dozing이 되고 1분 뒤에 재고, 끈 뒤 15초에 다시 쟀다. 바꾸기 전과 뒤를 한 번씩 부팅했다.

| 격리 칸 하나에 | 실제 램 |
| --- | --- |
| 프로세스와 빈 격리 칸, 가상 프로세서 하나까지 | 약 2.5~3.5 MiB |
| 가상 프로세서 하나를 더할 때마다 | 약 450 KiB(32개에 약 14 MiB, 64개에 약 30 MiB) |
| 가상 프로세서의 한도를 1에서 240으로 올릴 때 | 차이 없음 |
| 메모리를 붙이기만 할 때(1 GiB) | 약 1~2 MiB |
| 붙인 1 GiB에 드문드문 흩어진 쪽을 실제로 채울 때 | 약 5~7.5 MiB |

| 스레드를 옮기는 비용 | 시간 |
| --- | --- |
| 시스템 콜 하나의 왕복(비교) | 약 4 µs |
| 레지스터와 벡터 상태를 꺼내고 넣기 | 약 34 µs |
| 가상 프로세서 하나를 새로 만들기 | 약 3 ms |

| Android, 앱 없음 | 바꾸기 전 | 바꾼 뒤 |
| --- | --- | --- |
| 게스트 프로세스 | 74개 | 72개 |
| 끌 때 돌아온 램 | 2428 MiB | 2225 MiB |
| 그 가운데 게스트 메모리(커널 프로세스에 올라 있는 쪽) | 1046 MiB | 1053 MiB |
| 그 가운데 호스트 프로세스들의 개인 워킹 셋(렌더러 약 175 포함) | 약 520 MiB | 약 520 MiB |

- **바꾼 것:** 스레드는 쓰는 동안에만 가상 프로세서를 가진다. 쉬는 프로세서를 다른 스레드가 필요로 하면 레지스터를 옮기고 넘겨받는다. 2 ms 넘게 쉰 것만 넘겨받으므로 서로 빠르게 깨우는 스레드들은 각자 갖는다. 시스템 콜의 비용은 그대로다(4.2와 3.9 µs).
- **덤:** 프로세스 하나의 스레드가 240개를 넘을 수 있다. 하이퍼바이저의 한도는 이제 동시에 코드를 돌리는 스레드에만 걸린다. 스레드 300개가 함께 도는 시험이 통과한다.
- **남은 것:** 위 표의 두 줄을 뺀 약 650 MiB다. 프로세스 하나에 약 9 MiB이고, 고정 비용과 페이지 표의 합(5~7.5 MiB)에 남은 가상 프로세서를 더한 것과 비슷하다. 항목마다 따로 재지는 않았다.
- **커밋(R134):** 프로세스마다 예약되는 19 MiB 가운데 약 16 MiB는 게스트 메모리 8 GiB의 뷰를 통째로 여는 값으로 보인다. 크기만 바꾼 시험에서 뷰 1 GiB에 커밋이 2 MiB씩 늘었다(페이지 표의 크기, 쪽마다 8바이트). 8 GiB로는 따로 재지 않았다.
- **언제부터:** 스레드마다 가상 프로세서를 둔 것은 격리 칸의 첫 코드(`9de37c4cd`)부터다. 스레드가 적은 시험 프로그램에서는 드러나지 않았다.
- **격리 칸을 놓으면:** 프로세스 60개로 두 번 쟀다. 가상 프로세서 하나가 있는 격리 칸은 약 1.9~2.3 MiB를 쓰고, 지우면 거의 모두 돌아온다. 지우는 데 약 3.5 ms, 2 MiB 덩어리 64개를 붙여 다시 만드는 데 약 9 ms다. 레지스터는 이미 밖에 둘 수 있으므로, 오래 쉬는 프로세스는 격리 칸 없이 기다리다 깨어날 때 다시 만들 수 있다. 이렇게 하지 않으면 게스트 프로세스 72개의 격리 칸만으로 앱이 없을 때의 목표(100 MiB 미만)를 넘는다. 만든 결과는 R136에 있다.

## R136. 오래 쉬는 게스트 프로세스의 격리 칸과 풀의 뷰를 놓았을 때 (2026-12-16)

질문: 격리 칸을 놓고 깨어날 때 다시 만들면(R135) Android에서 실제로 얼마나 돌아오는가. 얼마나 쉬어야 놓는 것이 이득인가.

답: **30초 쉰 프로세스가 격리 칸과 풀의 뷰를 놓으면, 앱이 없는 Android가 쓰는 램이 1963 MiB에서 1703 MiB로, 커밋이 1353 MiB에서 476 MiB로 준다. CPU는 거의 늘지 않는다. 목표(100 MiB 미만)까지는 아직 멀다.**

**방법:** 소유자 PC(Core Ultra 7 155H, Windows 11 26300), Android 17, 앱 창 없음. Dozing이 되고 1분 뒤부터 60초씩 세 구간의 CPU 시간을 재고, 램은 `Available`이 끈 뒤 15초에 얼마나 늘어나는지로 쟀다. 설정마다 한 번에서 세 번 부팅했고, 같은 설정에서도 100 MiB 넘게 흔들렸다.

| 설정 | 끌 때 돌아온 램 | 게스트 프로세스들의 커밋 | 60초의 CPU: 게스트 프로세스들 / 커널 |
| --- | --- | --- | --- |
| 놓지 않음 | 1963, 1949, 2103 MiB | 1350~1382 MiB | 0.5~1.0초 / 0.6~1.4초 |
| 10초 뒤 격리 칸만 | 1893, 1844 MiB | 1318, 1415 MiB | 1.7~2.6초 / 2.1~7.8초(한 구간은 19초 / 36초) |
| 30초 뒤 격리 칸과 뷰 | 1703 MiB | 476 MiB | 1.1~1.3초 / 1.1~1.8초 |

- **10초는 짧다.** 10~15초마다 깨는 프로세스가 여럿이라, 놓고 다시 만드는 일이 되풀이된다.
- **19초와 36초를 쓴 구간**에는 게스트 프로세스가 66개에서 71개로 늘었다. Android가 무슨 일을 했는지는 확인하지 않았다.

| 풀의 뷰 하나(프로세스 40개의 평균) | 램 | 커밋 | 시간 |
| --- | --- | --- | --- |
| 8 GiB의 뷰를 열기 | 거의 없음 | 약 16 MiB | 약 0.03 ms |
| 1 GiB 안에 흩어진 쪽 512개를 만지기 | 약 2.1 MiB | 거의 없음 | 약 0.8 ms |
| 같은 범위의 쪽 4096개를 만지기 | 약 2.6~2.9 MiB | 0.5~1.7 MiB | 약 4.3 ms |
| 뷰를 닫기 | 1.4~2.3 MiB가 돌아온다 | 약 16 MiB가 돌아온다 | 약 2.6~3.2 ms |

- **8 GiB의 커밋은 이제 직접 쟀다.** R135의 짐작(약 16 MiB)과 같다.
- **시각 카운터:** 새로 만든 격리 칸의 TSC는 0부터 센다. 첫 가상 프로세서에 호스트의 값을 넣고 파티션의 시간을 시작시키면(`WHvResumePartitionTime`, 약 0.01 ms) 그 뒤에 만드는 프로세서도 같은 값을 센다. 시간이 시작되기 전에 만든 프로세서는 0부터 세고, 하나하나에 값을 넣으면 프로세서끼리 수십만 틱씩 어긋난다.
- **남은 램이 어디에 있는가:** 같은 빌드를 다시 두 번 부팅해 Dozing 뒤 130초에 재니 끌 때 돌아온 램이 1545, 1546 MiB였다. 풀의 쪽마다 모든 프로세스의 워킹 셋을 합쳐 한 번만 세면 아래와 같고, 합은 약 1500 MiB다.

| 무엇 | MiB |
| --- | --- |
| 풀(게스트 메모리): 커널이나 게스트 프로세스의 워킹 셋에 있는 쪽 | 533 |
| 풀: 커널이 `vmalloc` 창으로 보는 쪽(위와 조금 겹칠 수 있다) | 155 |
| Android 이미지의 파일 쪽(호스트의 파일 캐시. 끄면 대기 목록으로 간다) | 359 |
| 게스트 프로세스 69개의 개인 메모리 | 173 |
| 커널 프로세스의 개인 메모리 | 97 |
| 렌더러가 Android 때문에 더 쓴 개인 메모리 | 173 |
| 서비스가 더 쓴 개인 메모리 | 10 |

- **게스트가 말하는 값:** `MemTotal` 8230528 kB, `MemFree` 7747828 kB. 쓰는 것은 약 471 MiB이고(익명 221, 파일 92, 슬랩 60, 페이지 표 22, 커널 스택 13, 프로세서별 10, 나머지), `MemTotal`에 들지 않는 예약이 따로 약 154 MiB다.
- **예약의 대부분은 쪽 목록(`struct page`)이다.** 쪽마다 64바이트라 8 GiB에 128 MiB이고, 한 번도 쓰지 않는 램의 몫까지 시작할 때 채워진다. 이것만으로 목표(100 MiB 미만)를 넘는다.
- **시험 중에 본 것:** 프로세스마다 놓고 깨는 때를 커널의 로그로 적게 한 임시 빌드는 두 번 다 끄는 요청을 15초 안에 마치지 못했고, 한 번은 커널 프로세스가 코어 하나를 계속 썼다. 적지 않는 같은 코드에서는 나지 않았다. 원인은 찾지 않았다.

## R137. 게스트 커널이 램을 쓰는 만큼만 받게 했을 때 (2026-12-16)

질문: 커널이 램을 조금만 가지고 시작해 모자랄 때 더 받으면, 쪽 목록(R136에서 128 MiB)이 실제로 줄고 앱에는 여전히 전체 램이 보이는가.

답: **그렇다. 쪽마다 센 값으로 커널의 `vmalloc` 창이 155 MiB에서 44~49 MiB로, 커널 프로세스의 개인 메모리가 98 MiB에서 69~70 MiB로 줄었다. `MemTotal`은 그대로 약 8 GiB다. 다만 끌 때 돌아온 램에서는 차이를 확인하지 못했다.**

**방법:** 커널은 처음 1 GiB만 가지고 시작하고, 남은 쪽이 모자라면 회수를 시작하기 전에 128 MiB씩 더 받는다. 아직 받지 않은 몫은 남은 램으로 센다. R136과 같은 PC와 이미지로 부팅해 Dozing 뒤 130초에 쟀다. 설정마다 아래 열 하나가 부팅 한 번이다.

| 무엇 | 처음부터 8 GiB | 나눠 받기 | 나눠 받기와 여유 램을 양으로 |
| --- | --- | --- | --- |
| 커널이 받은 램 | 8192 MiB | 1408 MiB | 1024 MiB |
| `MemTotal` | 8230528 kB | 8356200 kB | 8356196 kB |
| `MemFree` | 7747828 kB | 7872332 kB | 7890004 kB |
| `vmalloc` 창으로 보는 쪽 | 155 MiB | 49 MiB | 44 MiB |
| 커널 프로세스의 개인 메모리 | 98 MiB | 70 MiB | 69 MiB |
| 풀에서 워킹 셋에 있는 쪽 | 525 MiB | 524 MiB | 519 MiB |
| 풀의 커밋 | 800 MiB | 640 MiB | 694 MiB |
| 렌더러의 개인 메모리(띄우기 전 46~51) | 221 MiB | 159 MiB | 214 MiB |
| 끌 때 돌아온 램 | 1546 MiB | 1246 MiB | 1565 MiB |

- **끌 때 돌아온 램은 이 크기의 변화를 재지 못한다.** 같은 나눠 받기인데 두 번의 차이가 319 MiB다. 렌더러의 차이는 그중 55 MiB뿐이고 나머지는 설명하지 못했다.
- **램을 한꺼번에 쓸 때:** CI의 커널 시험에서 1 GiB로 시작한 커널이 1536 MiB를 한꺼번에 요청해 모두 받았고, 앞뒤의 전체 크기가 같았다(4067 MiB).
- **여유 램은 비율이 아니라 양이어야 한다.** Android의 `extra_free_kbytes.sh`는 비워 둘 양(이 설정에서 196704 kB)을 지금 있는 램의 비율로 바꿔 `watermark_scale_factor`에 적는다. 1 GiB일 때 정한 비율이 남으면 8 GiB에서는 약 1.5 GiB를 비워 두게 된다. 둘째 열에서 1408 MiB까지 받은 것도 이 때문이다(`low` 69519쪽). 커널에 `/proc/sys/vm/extra_free_kbytes`가 있으면 스크립트가 그 양을 그대로 적는다. 셋째 열은 그렇게 한 것이고, `low`가 50416쪽(커널의 1240쪽 + 49176쪽)이었다.
- **셋째 열에서 풀의 쪽이 쓰이는 곳**(쪽 목록을 호스트에서 읽어 셈, 워킹 셋에 있는 것): 익명 191 MiB, 슬랩 55, 파일 81, 페이지 표 21, 비어 있는데 돌려주지 않은 것 87, 프로세서별 목록 등 22, 그 밖 56.
- **한계:** 한 번 받은 램의 쪽 목록은 줄지 않는다. 램의 크기가 128 MiB로 나누어떨어지지 않으면 끝의 남는 부분은 쓰지 않는다.

## R138. 렌더러가 뜨는 시간과, 떠 있기만 할 때의 램 (2026-12-17)

질문: 쉬는 동안 렌더러를 끝냈다가 필요할 때 다시 띄우려면 얼마나 빨리 떠야 하고, 지금은 어디에 시간을 쓰는가.

답: **뜨는 데 약 1.65초 걸렸고 절반 이상이 Vulkan 드라이버를 되풀이해 시작하는 데 들었다. 두 가지를 고쳐 약 0.86초가 되었고, 막 뜬 렌더러의 커밋은 148 MiB에서 103 MiB가 되었다. 남은 103 MiB 중 56 MiB는 Intel 드라이버가 읽어 둔 셰이더 캐시다.**

**방법:** 소유자 PC(Intel Arc 내장 그래픽 드라이버 32.0.101.9150, NVIDIA RTX 4050, Windows 26300)에서 창 관리자와 렌더러만 띄우고 게스트는 띄우지 않았다. 판마다 세 번씩 번갈아 띄웠다.

| 판 | 뜨는 시간 | 드라이버 살펴보기 | 커밋 | 전용 워킹 셋 | 라이브러리 |
| --- | --- | --- | --- | --- | --- |
| 전 | 1610~1736 ms | 907~973 ms | 147~148 MiB | 103 MiB | 83개 |
| 그릴 GPU의 드라이버만 | 1591~1688 ms | 829~895 ms | 105~106 MiB | 80 MiB | 74개 |
| 그리고 드라이버를 한 번만 시작 | 847~876 ms | 465~477 ms | 103 MiB | 79 MiB | 74개 |

- **그릴 GPU의 드라이버만 싣는 기능이 이 PC에서는 돌지 않고 있었다.** 드라이버가 등록한 값(`VulkanDriverName`)을 문자열 목록(`REG_MULTI_SZ`)으로만 물었는데, 이 PC의 Intel과 NVIDIA 드라이버는 문자열 하나(`REG_SZ`)로 등록한다. Windows는 종류가 다르면 `STATUS_INVALID_PARAMETER`로 거절한다.
- **Intel 드라이버는 프로그램 이름마다 셰이더 캐시 파일을 두고, 시작할 때 통째로 읽어 푼다.** 같은 시험 프로그램이 이름이 `look.exe`면 인스턴스를 만드는 데 107 ms와 커밋 25 MiB가 들고, `dsa-gfx.exe`면 418 ms와 80 MiB가 든다. 이때 23 MiB를 읽는다. `%USERPROFILE%\AppData\LocalLow\Intel\ShaderCache`에 이 크기의 파일(23,689,417바이트)이 있다. 앱 이름(`pApplicationName`)과 엔진 이름을 바꿔도 같다.
- **앞의 인스턴스가 살아 있으면 다음 인스턴스는 9 ms다.** 그래서 살펴볼 때 만든 인스턴스를 gfxstream이 자기 것을 만들 때까지 둔다.
- **캐시의 몫:** 같은 렌더러를 캐시가 없는 이름으로 띄우면 커밋 47 MiB, 전용 워킹 셋 23 MiB이고 533 ms에 뜬다. 즉 이 PC에서는 캐시가 56 MiB와 약 0.3초다. 이름을 바꾸는 것은 답이 아니다. 새 이름의 캐시도 앱을 쓰는 만큼 커진다.
- **한계:** 캐시의 크기는 지금까지 이 PC에서 그린 것에 달렸다. 여기에는 개발하며 띄운 많은 앱의 것이 들어 있다. NVIDIA와 AMD 드라이버가 같은 일을 하는지는 재지 않았다.

## R139. 쉬는 게스트 프로세스의 호스트 쪽 개인 메모리가 무엇인가 (2026-12-17)

질문: 앱이 없는 Android에서 게스트 프로세스 70개의 호스트 프로세스가 개인 메모리를 약 205 MiB 쓴다. 무엇이고, 무엇을 줄일 수 있는가.

답: **약 75 MiB는 게스트 프로그램 자신의 쪽이다. 약 80 MiB는 힙이고, 그 가운데 19 MiB가 쉬는 동안 아무도 읽지 않는 페이지 표였다. 쉴 때 표의 항목만 남기게 해서 205 MiB가 189 MiB가 되었다.**

**방법:** 소유자 PC(Core Ultra 7 155H, Windows 11 26300), Android 17, 앱 창 없음. Dozing이 되고 약 100초 뒤에 프로세스마다 워킹 셋의 쪽을 하나씩 보고, 공유가 아닌 것을 예약의 종류로 나눠 셌다. 힙 안의 몫은 할당을 크기별로 세는 임시 빌드로 쟀다.

| 무엇(70개의 합) | MiB |
| --- | --- |
| 게스트 프로그램 자신의 쪽 | 75 |
| 힙 | 약 80 |
| 그 가운데 페이지 표(64 KiB 덩어리) | 19 |
| 그 가운데 붙인 쪽의 목록 | 11 |
| DLL의 고친 쪽, 스택, 그 밖 | 약 50 |

| 설정 | 개인 메모리의 합 |
| --- | --- |
| 바꾸기 전 | 202, 202, 205 MiB |
| 쉴 때 페이지 표를 접음 | 188, 189, 189 MiB |
| Windows의 segment heap만 켬 | 196 MiB |
| 접고, 힙의 빈 몫도 돌려주게 함(`HeapOptimizeResources`, `HeapCompact`) | 184 MiB |

- **표 하나에 항목이 적다.** 5283개 가운데 3237개가 512칸 중 16칸 이하만 쓴다.
- **힙의 나머지(약 50 MiB)는 우리 할당이 아니다.** 빈 프로그램이 격리 칸을 하나 만들면 힙이 이미 약 300 KiB이고, 나머지는 풀었지만 힙이 놓지 않은 조각으로 보인다. 따로 확인하지는 않았다.
- **넣지 않은 것:** segment heap과 빈 몫 돌려주기는 5~9 MiB라 얻는 것이 적다.
- **커널 프로세스(`dsx-process-kernel.exe`)도 같은 방법으로 봤다.** 부팅이 끝날 무렵 64 MiB였고, 그 가운데 55 MiB가 시작할 때 읽은 파일의 원본이었다(첫 파일 묶음 41.9 MiB, 커널 파일 13.2 MiB). 게스트의 메모리에 옮긴 뒤에는 아무도 읽지 않는다. 옮긴 뒤 바로 놓게 하니 9 MiB가 되었다(PR 1750).
- **드문 멈춤을 봤다.** segment heap 빌드의 첫 부팅 한 번이 시작 뒤 6초쯤 멈췄다. 커널의 기록으로는 한 코어가 `misctrl`의 코드를 돌리는 채로 다른 코어의 요청에 답하지 않았다. 같은 빌드로 더 부팅한 9번은 괜찮았다. 원인을 찾지 못했고, segment heap 때문인지도 모른다.
- **다른 멈춤 하나는 원인을 찾았다.** 쉬던 프로세스를 adb로 깨웠을 때 커널이 그 프로세스의 답을 170초 넘게 기다린 일이 한 번 있었다. 그때 기록에 `thread 'threads' has overflowed its stack`이 있다. 커널의 변경을 적용하는 이 스레드의 스택은 64 KiB인데, 쉬던 격리 칸을 다시 만드는 데 release 빌드는 약 48 KiB, debug 빌드는 약 70 KiB를 쓰고 끝의 20 KiB는 쓸 수 없다. 격리 칸을 이 스레드에서도 다시 만들게 한 5ccede053(PR 1747)부터 그랬다.
  - 같은 빌드로 쉬던 Android를 다시 깨우니 두 번 안에 같은 기록이 나왔다. 이때는 그 프로세스가 끝나지 않고 계속 돌았다. 넘침을 누가 받아 넘겼는지는 확인하지 못했다.
  - 스택을 다른 스레드와 같은 256 KiB로 하니, 32~36초씩 쉬게 하고 깨우기를 60번 하는 동안 한 번도 나오지 않았다.

## R140. 새 구조에서 연결 정보 보이기와 앱의 VPN: 커널에 네트워크 장치가 필요한가 (2026-12-17)

소스를 읽어 확인한 것이다. 아직 돌려 보지 않았다. 본 것: `android17-release`의 bionic(`ifaddrs.cpp`, `net_if.cpp`), libcore(`NetworkInterface.java`), netd(`RouteController.cpp`, `PhysicalNetwork.cpp`, `XfrmController.cpp`), `ConnectivityService.java`, `Vpn.java`와 `com_android_server_connectivity_Vpn.cpp`, sepolicy, 고정한 커널의 `rtnetlink.c`, `socket.c`, `af_inet.c`, wireguard-go(`tun_linux.go`)와 wireguard-android(`api-android.go`), gVisor의 hostinet(`stack.go`).

**연결 정보는 장치 없이 보일 수 있다.**

- 앱의 `getifaddrs`와 `NetworkInterface`는 `RTM_GETADDR`과 `AF_INET` 데이터그램 소켓의 `ioctl`(이름, 번호, 상태, MTU)만 묻는다. `RTM_GETLINK`은 SELinux가 앱에 막는다.
- `AF_UNSPEC`의 `RTM_GETADDR`은 커널이 등록된 프로토콜 계열마다 `dumpit`을 불러 답을 모은다(`rtnl_dump_all`). 쓰지 않는 계열로 우리 `dumpit`을 등록하면 커널 소스를 고치지 않고 호스트의 주소를 답에 넣을 수 있다. `ioctl`은 소켓의 `proto_ops`가 장치 쪽보다 먼저 받으므로 우리 소켓 코드가 답할 수 있다.
- 연결 종류, SSID, 상태는 에이전트가 프레임워크에 알린다. `ConnectivityService`는 netd가 없는 장치 때문에 실패해도 기록만 하고 계속한다.
- gVisor의 hostinet도 호스트의 목록을 그때마다 읽어 자기 프로그램에 답한다.
- 이 길로 보이지 않는 것: `RTM_GETLINK`과 `/sys/class/net`(시스템 프로세스와 루트만 읽는다). 멀티캐스트 가입은 우리 데이터그램 코드가 호스트 소켓에 대신 해야 한다.

**앱의 VPN에는 TUN이 있어야 한다.** 다른 길을 하나씩 보았다.

| 길 | 되지 않는 까닭 |
|---|---|
| TUN 대신 소켓 쌍이나 파이프를 앱에 주기 | WireGuard(wireguard-go)는 받은 파일에 `TUNGETIFF`를 묻고 실패하면 시작하지 않는다. sepolicy가 앱에 허락하는 것도 `tun_device`의 이 `ioctl`이다 |
| 장치(`net_device`) 없이 우리가 만든 `/dev/tun` | 앱의 연결을 IP 패킷으로 만드는 것은 커널의 TCP/IP이고, 커널의 경로는 반드시 장치를 가리킨다(`fib_nh_dev`). 장치가 없으면 TCP/IP를 따로 하나 더 만들어야 한다 |
| 호스트의 VPN으로 대신하기 | VPN 프로토콜은 앱 안에 있다. 호스트에는 앱이 주는 패킷을 받을 자리가 없고, 만들려면 호스트에 가상 네트워크 드라이버를 깔아야 하며 PC 전체에 걸린다 |
| IPsec 터널(`vti`) | 안드로이드가 직접 하는 IKEv2 VPN의 것이고 이것도 커널의 네트워크 장치다. `VpnService` 앱은 쓰지 않는다 |

TUN 장치는 앱이 VPN을 켤 때 프레임워크가 `/dev/tun`을 열고 `TUNSETIFF`로 만들며, 파일을 닫으면 없어진다.

**결정(2026-12-17).** 연결 정보는 장치 없이 질문에만 답하는 방법으로 만든다. VPN 앱은 지원하고, FR-28에 TUN 하나만 예외로 적는다(소유자 결정).

**남은 일.** 지금 우리 소켓 코드는 loopback이 아닌 연결을 모두 호스트 소켓으로 보내므로, VPN이 켜져도 앱의 통신이 TUN으로 가지 않는다. 안드로이드의 경로 규칙을 물어 TUN이면 커널의 길로 보내야 한다. `hosted.config`에 함께 켜져 있던 `DUMMY`, `IFB`, `VETH`는 예외에 들지 않아 뺐고, 그 커널로 안드로이드가 끝까지 뜬다(PR 1761).

## R141. GitHub의 ARM64 러너에서 가상 머신과 격리 칸을 만들 수 있는가 (2026-12-17)

ARM64 PC에서만 나는 부팅 결함을 CI에서 잡을 수 있는지 보려고, 러너마다 하이퍼바이저에 파티션을 하나 청해 보았다. 짧은 작업을 임시 브랜치에서 한 번 돌렸다(실행 49882477052의 이름은 Checks, 합치지 않았다).

| 러너 | 하이퍼바이저 | 격리 칸(WHP) | 가상 머신 |
|---|---|---|---|
| `windows-2025`(x64, 10.0.26100) | 있다 | 파티션과 프로세서를 만든다 | Hyper-V VM이 켜진다 |
| `windows-11-arm`(Cobalt 200, 10.0.26200) | 없다(`HypervisorPresent` 0) | `WHvCreatePartition`이 `0xc0351000` | 만들어지지만 켜지지 않는다 |
| `ubuntu-24.04`(x64) | `/dev/kvm` 있다 | 해당 없음 | 켜 보지 않았다 |
| `ubuntu-24.04-arm` | `/dev/kvm` 없다 | 해당 없음 | 켜 보지 않았다 |

- `windows-11-arm`에는 Hyper-V 기능이 이미 켜져 있고 `hypervisorlaunchtype`도 `Auto`인데 하이퍼바이저가 돌지 않는다. `HypervisorPlatform`은 꺼져 있어 켰지만 다시 시작해야 적용되고, 러너는 다시 시작할 수 없어 그 뒤는 보지 못했다. 하이퍼바이저 자체가 돌지 않으므로 결과가 달라질 것으로 보지 않는다.
- `ubuntu-24.04-arm`의 커널은 쪽이 4 KiB이고 `SECCOMP_FILTER`, `USER_NS`가 켜져 있으며 binder가 모듈(`m`)로 있다. 격리 칸이 필요 없는 Linux 호스트의 구조라면 이 러너에서 안드로이드를 띄우는 시험을 할 수 있다. 그 호스트와 arm64 커널의 `arch/`는 아직 없다.

**결정.** ARM64 러너에서는 하이퍼바이저가 필요 없는 부분을 시험한다. 코어의 채널, 멈춤 선, 연결, 소켓, 쪽의 주인 시험은 x86-64에서만 컴파일되게 되어 있었지만 프로세서와 상관없는 코드라 두 프로세서에서 돌리고, `ubuntu-24.04-arm`을 기본 검사에 더한다. ARM64 Windows의 부팅은 CI로 확인할 수 없다.

## R142. 앱 프로세스가 컨테이너 안에서 호스트의 프록시와 PAC를 목적지마다 물을 수 있는가 (2026-12-17)

FR-28은 호스트의 시스템 프록시와 PAC를 호스트 쪽에서 목적지마다 따르라고 한다. 새 구조에서 앱의 연결은 그 앱의 호스트 프로세스가 만들고, 그 프로세스는 AppContainer 안에서 돈다. 이 PC(Windows 11 Pro 10.0.26300)에서 임시 컨테이너 `dsx.test.wpad`를 만들어 그 안의 프로그램으로 물어 보았다. 컨테이너는 시험 뒤에 지웠다.

| 물은 것 | 결과 |
|---|---|
| `WinHttpGetIEProxyConfigForCurrentUser` | 컨테이너 안에서도 사용자의 설정을 읽는다. 1.5~4.4 ms |
| `WinHttpGetProxyForUrlEx`, 이 PC에서 띄운 PAC 주소를 준 경우 | WinHTTP의 서비스가 스크립트를 받아 돌리고 목적지마다 다르게 답한다. `a.test`는 `p.test:3128` 다음 직접, `b.test`는 직접 |
| 같은 질문의 시간 | 첫 질문 42~90 ms, 그 뒤 0.4~3.4 ms |
| 이 PC의 설정 | 프록시 없음, 자동 감지만 켜짐. 네트워크가 알려 주는 스크립트(WPAD)는 없다(오류 12180) |

- 스크립트를 받고 돌리는 일은 WinHTTP의 서비스가 하므로, 컨테이너 안의 프로세스에 스크립트 엔진이나 네트워크 권한을 더 줄 필요가 없다.
- 첫 판은 콜백에 넘긴 상자를 콜백에서 풀었고, 시험 프로그램이 힙이 깨져 끝났다(`STATUS_HEAP_CORRUPTION`). 기다리는 쪽을 번호로 찾는 표로 바꾸자 시험이 세 번 모두 통과했다. 콜백이 어느 때 다시 왔는지는 확인하지 않았다.

**결정.** FR-28에 예외가 필요 없다. 호스트에 프록시가 있을 때만 안드로이드에 게스트 자신의 주소 `127.0.0.1:3128`의 프록시를 알리고(그 포트에서 게스트의 프로그램이 들으면 그쪽이 먼저다), 그 주소로 온 연결은 커널이 앱의 호스트 프로세스에 넘긴다. 그 프로세스가 요청의 머리(`CONNECT` 또는 주소 전체를 쓴 요청)를 읽어 목적지마다 WinHTTP에 묻고, 프록시(HTTP, SOCKS5)나 목적지까지 이은 소켓을 커널 프로세스에 돌려준다. 그 뒤의 통신은 보통 연결과 같아 복사하는 스레드가 없다. 앱의 프로세스가 잇는 까닭은 호스트가 연결을 만든 프로그램으로 구분하기 때문이다.

**남은 일.** 회사 프록시가 Windows 로그인으로 인증을 요구할 때(407, Negotiate와 NTLM)는 아직 따르지 않는다. 컨테이너 안에서 사용자의 자격 증명을 쓰려면 `enterpriseAuthentication` 권한이 있어야 하는데, 지금 컨테이너에는 없다.

## R143. 쉬는 동안 렌더러를 끝내고 다시 띄우기: Android 이미지로 확인 (2026-12-19)

NFR-1은 창이 없으면 렌더러를 끝내라고 하고, INTENT D29와 NFR-5는 렌더러가 끝나도 다시 떠서 다시 그리라고 한다. PR 1774 직전의 브랜치로 새 구조에서 Android를 띄워 렌더러가 끝나고 돌아오는지 보았다.

**방법.** 이 PC(Intel GPU)에서 설치하지 않고 `.scratch`의 호스트로 돌렸다. 이미지는 develop `fc1b06b97`의 Development build(run 50415997273), 커널은 프록시 브랜치의 Android용 코어 커널(run 50417026829), `dsa-hostd`는 develop, 창 관리자와 렌더러는 이 브랜치의 것이다. Android가 쉬기(Dozing)에 들어간 뒤 90초 기다리고 `screencap`을 두 번, 75초 더 기다린 뒤 한 번 더 찍었다. 앱은 열지 않았다.

| 단계 | 렌더러(개인 작업 집합) | 본 것 |
|---|---|---|
| Android가 뜬 뒤 | 254 MiB | 1320 ms에 떴다 |
| 쉰 지 90초 | 없다 | "stopped, with nothing to draw: it exited normally" |
| `screencap` | 249 MiB | 752 ms에 다시 떴다. SurfaceFlinger: "RenderEngine built its GPU context again after a GPU device loss (reset 1)" |
| 다시 쉰 뒤 | 없다 | 다시 끝났다 |
| `screencap` | 재지 않았다 | 735 ms에 다시 떴다(reset 2) |

- `screencap`은 세 번 모두 0으로 끝났다. 앱이 없고 게스트에 런처가 없으므로 그림은 빈 화면이다.
- 표의 "없다"에도 `dsa-gfx`가 34 MiB로 잡힌 것은 함께 돌던 설치된 DSA의 렌더러다.
- 렌더러가 끝나면 게스트의 Vulkan 연결이 끊기고, SurfaceFlinger는 장치를 잃었다고 보고 GPU 컨텍스트를 다시 만든다. 그 사이 "No EGL context yet"은 한 번도 나오지 않았다.
- 같은 부팅에서 Android에 기본 네트워크가 없었다("Active default network: none"). 에이전트가 네트워크의 능력을 넣다가 예외로 실패했고, PR 1775로 고쳤다.

**결정.** 쉬는 동안 렌더러를 끝내는 것을 develop에 넣었다(PR 1774). 다시 뜨는 데 1초가 안 걸리고, 앱을 열 때는 앱과 함께 띄운다.

**남은 일.** 앱 창이 열린 채로 렌더러가 다시 떴을 때 그 창이 다시 그려지는지는 보지 않았다. GPU 컨텍스트를 쥔 채 쉬던 앱은 장치를 잃은 것으로 받으므로, 그것을 다루지 않는 앱은 다시 그리지 못할 수 있다.

## R144. macOS 호스트의 커널 프로세스와 게스트 프로세스: 커널의 자리, 쪽 크기, 메모리 (2026-12-20)

B10은 macOS(Apple silicon)에서 커널을 커널 프로세스로, Android 프로세스를 각각 Hypervisor.framework 격리 칸을 가진 호스트 프로세스로 돌린다(FR-48). 격리 칸 자체는 PR 1835로 있다(`dsx/syscall/compartment.macosArm64.rs`). 그 위를 짓기 전에 세 가지를 정해야 했다. 커널이 프로세스 안에서 바로 도는가 하이퍼바이저의 프로세서 안에서 도는가, 호스트의 16 KiB 쪽과 커널의 4 KiB 쪽이 어떻게 만나는가, 메모리를 무엇으로 만들고 어떻게 넘기는가.

**방법.** Mac이 없으므로 재지 않았다. XNU의 공개 소스(`apple-oss-distributions/xnu` `main`, 2026-12-20에 받음)의 `osfmk/vm/vm_map.c`, `osfmk/vm/vm_memory_entry.c`, `osfmk/vm/vm_object.c`, `bsd/kern/posix_shm.c`, `bsd/sys/mman.h`, `osfmk/mach/memory_entry.defs`를 읽었다. 이 저장소의 커널(`dsx/kernel/linux/arch/hosted/`), 격리 칸, 코어(`dsx/process/guests.rs`, `dsx/memory/`)를 읽었다. Hypervisor.framework와 Android 쪽은 아래 출처의 문서를 읽었다.

| 물은 것 | 찾은 것 | 출처 |
|---|---|---|
| 격리 칸의 둘째 단계 변환 단위 | macOS 15까지 `hv_vm_map`은 호스트 쪽(16 KiB) 단위다. macOS 26에 `hv_vm_config_set_ipa_granule`(`HV_IPA_GRANULE_4KB`)이 생겼다 | QEMU hvf 패치(patchew, 2026-03~04), `applevisor` 1.0.0 |
| 격리 칸 안의 첫째 단계 | 격리 칸은 자기 페이지 표를 4 KiB 단위로 만들고(`aarch64.rs`의 `tcr`), 호스트 메모리를 블록(64 KiB, 2 MiB)으로 붙인다(`blocks.rs`). 4 KiB 쪽 하나를 블록 안 어디든 가리킨다 | 이 저장소 |
| 커널이 호스트에 돌려주는 메모리 | 쪽 보고(`mm/report.c`)가 64 KiB 이상, 그 크기에 맞춘 덩어리로만 돌려준다 | 이 저장소 |
| 게스트 프로세스의 개인 쪽 | 커널이 풀에서 `at`에 둔 쪽은 프로세스의 개인 주소에서도 `at`에 둔다(`own.rs`). 이웃한 풀의 쪽은 대개 다른 프로세스나 커널의 것이다 | 이 저장소 |
| 이름 있는 메모리 항목의 회계 | `MAP_MEM_NAMED_CREATE`에 `MAP_MEM_LEDGER_TAGGED`를 주면 만든 작업이 주인이 되어 그 발자국(footprint)에 잡힌다. 자기 자신을 주인으로 두는 데 권한이 필요 없다. 항목의 객체는 `MEMORY_OBJECT_COPY_NONE`이다 | `vm_memory_entry.c` |
| POSIX 공유 메모리의 회계 | `pshm_truncate`는 `MAP_MEM_NAMED_CREATE`만 주고 주인을 정하지 않는다. 한 객체는 `ANON_MAX_SIZE`(4 GiB 남짓)까지다 | `posix_shm.c` |
| 나눠 가진 객체의 쪽 버리기 | `MADV_FREE_REUSABLE`은 복사 전략이 대칭이 아니고 복사본과 그림자가 없는 객체라면 여럿이 매핑해도 쪽을 버린다(`kill_pages = 1`): 압축된 사본을 지우고 남은 쪽은 깨끗한 재사용 쪽이 되어 발자국에서 빠진다. 내용은 정해지지 않는다. `MADV_ZERO`(11)는 남은 쪽을 0으로 만들고 압축된 사본을 버린다. 실행 가능한 항목은 거절한다 | `vm_map.c`(`vm_map_reusable_pages`, `vm_map_zero`), `mman.h` |
| 다른 프로세스의 메모리 읽기 | 작업 포트(`mach_task_self()`)는 옮길 수 없는 포트가 되어 메시지로 보낼 수 없다. `task_for_pid`는 디버거 권한이 필요하다 | XNU 시험 `imm_pinned_control_port*.c` |
| 쓰면서 실행하는 쪽 | Apple silicon은 한 쪽을 쓰기와 실행에 동시에 열지 않는다(`MAP_JIT`만 예외이고 스레드마다 둘 중 하나). 다른 주소에 실행용으로 한 번 더 매핑하는 것은 hardened runtime에서 `com.apple.security.cs.allow-unsigned-executable-memory`가 있으면 된다 | [Apple, Hardened Runtime](https://developer.apple.com/documentation/security/hardened-runtime) |
| 16 KiB Android | 4 KiB로 정렬된 네이티브 코드를 가진 앱은 16 KiB 기기에서 "16 KB backcompat" 모드로만 돌고, AOSP 문서는 일부 앱만 된다고 한다. Google Play는 2027-02-01부터 16 KiB를 따르지 않는 업데이트를 받지 않는다 | source.android.com 16 KB backcompat, developer.android.com 16 KB page sizes |
| GitHub의 macOS 러너 | Apple silicon 러너는 가상 머신이라 중첩 가상화가 없다. Hypervisor.framework가 VM을 만들지 못한다 | [GitHub, Supported runners](https://docs.github.com/en/actions/reference/runners/github-hosted-runners), [runner-images 9460](https://github.com/actions/runner-images/issues/9460) |

**결정 1. 커널은 커널 프로세스 안에서 EL0 코드로 바로 돈다.** Windows와 Linux와 같다. 커널의 `arch/hosted`는 호스트의 표(`host_table`)를 함수로 부르는 보통의 EL0 코드이고, 그 코드가 바라는 것을 macOS가 프로그램에게 다 준다. 결함과 끼어들기는 시그널(`SIGSEGV`, `SIGBUS`, `SIGILL`과 그 `ucontext`)과 `pthread_kill`로, 써 넣은 명령은 `sys_icache_invalidate`로, 시계와 타이머는 `mach_absolute_time`과 kqueue의 `EVFILT_TIMER`로, 호스트 시계가 바뀐 소식은 `notify_register_file_descriptor("com.apple.system.clock_set")`의 파일 설명자로 받는다. 하이퍼바이저 프로세서 안에 두려면 커널이 EL1에서 자기 페이지 표와 하이퍼콜로 호스트를 부르는 두 번째 `arch/`가 있어야 하고, 그것은 D1이 없앤 VM이다. macOS는 EL0의 `mrs`로 ID 레지스터를 읽게 하지 않으므로, 커널이 프로그램에 주는 프로세서의 모습은 격리 칸이 이미 묻는 값(`Shape`)에서 가져온다. 게스트의 프로그램이 실제로 도는 곳이 그 격리 칸이기 때문이다.

- 쓰면서 실행하는 쪽은 두지 않는다. 커널 이미지의 코드는 이미지 파일의 쪽을 실행용으로만 매핑한다(재배치는 실행을 열기 전에 쓴다). BPF JIT처럼 커널이 쓰는 코드는 지금처럼 풀의 주소에서 쓰고 창(`Window`)의 다른 주소에서 실행한다. 커널 프로세스는 위의 권한을 받는다.

**결정 2(2026-12-20에 다시 정함). macOS의 커널은 4 KiB 쪽 그대로 돌고, 커널이 자기 주소에 만드는 창만 16 KiB 단위로 맞춘다.**

처음 판단은 16 KiB 커널이었다. 소유자는 이것을 받지 않았다. 4 KiB로 정렬된 네이티브 코드를 가진 앱이 Android의 16 KB backcompat 모드로만 돌아 D1의 조건 1(호환성)을 깎기 때문이다. 커널을 하이퍼바이저 프로세서 안 EL1에서 4 KiB 표로 돌리는 길은 D1이 없앤 VM이라 이것도 아니다. 두 길이 잃는 것의 원인을 따로 보면, 16 KiB 커널은 게스트의 쪽 크기 자체를 바꾸어서, VM은 4 KiB 매핑을 하이퍼바이저에 맡겨서 잃는다. 그래서 게스트의 쪽은 4 KiB로 두고, 커널이 자기 주소에 만드는 창(vmalloc, vmap, vmemmap, BPF 코드)만 16 KiB 단위로 맞출 수 있는지 보았다.

**본 것.** 고정한 커널(ACK `android17-6.18-2026-12`, `5bdf44a6fa30`)의 `mm/vmalloc.c`, `mm/percpu-vm.c`, `mm/percpu.c`, `mm/slub.c`, `kernel/bpf/ringbuf.c`, `kernel/bpf/syscall.c`, `drivers/dma-buf/heaps/system_heap.c`, `drivers/gpu/drm/drm_gem_shmem_helper.c`, `fs/fuse/readdir.c`, `fs/erofs/`, `arch/Kconfig`를 읽었다. 설정은 tinyconfig에 `arch/hosted/configs/hosted.config`와 `dsa/kernel/hosted.config`를 더한 것이다. 이 저장소의 `arch/hosted/mm/vmap.c`, `dsx/memory/window*.rs`, `own*.rs`, `dsx/kernel/owners.rs`, `dsx/syscall/blocks.rs`도 읽었다. 빌드하거나 재지는 않았다.

**원리.** 16 KiB 호스트 쪽 하나가 커널 쪽 넷과 같은 메모리를 보이려면, 그 넷은 물리적으로 이어지고 16 KiB에 맞춘 한 묶음이어야 한다. 흩어진 쪽을 매핑하는 길은 `arch/`가 무엇을 해도 창에 보일 수 없다. 사용자 매핑과 같은 쪽을 동시에 나눠 쓰는 길이면 복사로도 대신할 수 없다.

| 길 | 이 설정에서 | `arch/`만으로 | 고칠 곳 |
|---|---|---|---|
| `vmalloc`, `vzalloc`, `__vmalloc`(`vm_flags` 0, `vmalloc.c:3991, 4022`) | 닿는다 | 안 된다. 묶음은 `VM_ALLOW_HUGE_VMAP`일 때만 쓴다(`:3865`) | `mm/vmalloc.c` |
| `kvmalloc`, `vmalloc_huge` | 닿는다 | 반만 된다. `arch_vmap_pte_supported_shift`가 14를 주면 order-2로 받지만, 실패하면 order-0로 다시 한다(`:3954`) | `mm/vmalloc.c` |
| `vmalloc_user`, `bpf_map_area_alloc`(`syscall.c:392-405`) | 닿는다 | 안 된다 | `mm/vmalloc.c` |
| `vmap()`, `vm_map_ram`(`:3516-3545`, `:3047-3073`) | BPF ringbuf, dma-buf system heap, drm shmem, FUSE readdir, EROFS 압축 풀기 | 안 된다 | 각 호출자 |
| percpu 동적 덩어리(`percpu-vm.c:95, 196`) | 늘 닿는다 | 안 된다 | `mm/percpu-vm.c` |
| BPF JIT(`arch/hosted/net/bpf_jit.c:27`), vmemmap(`vmap.c:166`) | 닿는다 | 된다 | `arch/hosted` |
| 커널 스택 | 창이 아니다. `VMAP_STACK`이 꺼져 있고, 스택은 직접 매핑의 16 KiB order-2 덩어리다(`stack.h:13-14`) | 할 일 없음 | 없음 |

처음 판단은 커널 스택을 창에 넣었다. 이것은 틀렸다.

**개인 쪽.** 4배는 피할 수 있다. 격리 칸의 첫째 단계 표는 4 KiB이고 블록 안 어디든 가리키므로(`blocks.rs`), 게스트 프로세스가 자기 쪽을 풀 번호 자리(`own.rs`)가 아니라 빽빽한 자리에 두면 된다. 자리는 쪽의 주인 항목(`owners.rs`)에 적는다. 파일의 쪽은 64 KiB 보기이고, 공유 메모리와 zygote의 COW 원본은 풀의 블록이라 낭비가 없다. 남는 것은 풀 쪽이다. 프로세스로 옮겨 간 쪽의 풀 사본을 Windows는 4 KiB로 버리지만(`guests.rs`의 `discard(at, PAGE)`), macOS는 16 KiB 묶음이 다 비어야 버린다. 이 낭비는 Mac에서 잰다.

**결정.** `arch/`만 새로 쓴다는 규칙 안에서는 4 KiB 커널을 macOS에서 돌릴 수 없다. 그래서 소유자가 2026-12-20에 macOS 빌드에만 `arch/` 밖의 고침을 받았다(INTENT D1, SPEC FR-48). 고침은 메모리 관리의 판단을 바꾸지 않고, 커널 안 매핑의 할당 단위만 16 KiB로 키운다.

- `mm/vmalloc.c`: 아키텍처가 정하는 최소 단위를 모든 `VM_ALLOC`과 `vmap` 영역에 적용하고, 그 아래로 되돌아가지 않게 한다.
- `mm/percpu-vm.c`: order-2 네 쪽 단위로 채운다.
- BPF ringbuf: order-2로 받고, 데이터는 16 KiB 이상으로 한다.
- system heap: order {8, 4, 2}로 한다.
- FUSE readdir와 EROFS: 따로 받은 버퍼에 복사한다.
- drm shmem: 실제로 닿는지 먼저 확인한다.
- `arch/hosted`: `HAVE_ARCH_HUGE_VMAP`, `HAVE_ARCH_HUGE_VMALLOC`, `arch_vmap_pte_supported_shift() = 14`, `kernel_sync`와 `hide`를 16 KiB 묶음으로, vmemmap을 16 KiB로, BPF JIT를 16 KiB 정렬로.
- 호스트(Rust): `window.macos.rs`와 호스트 쪽 단위, 개인 쪽의 빽빽한 자리, 풀을 16 KiB로 버리기.

대가는 이렇다. vmalloc 영역마다 최대 12 KiB가 늘어난다. order-2를 못 받으면 vmalloc이 실패한다. 커널 판을 올릴 때마다 고침을 옮긴다. 4 KiB와 8 KiB BPF ringbuf를 만들 수 없는데, 앱은 BPF 맵을 만들지 못하므로 시스템 구성 요소에만 해당한다.

**Linux 16 KiB 호스트(Asahi).** 커널의 창은 같은 길로 맞출 수 있다. 앱 쪽은 그렇지 않다. Linux에서는 게스트 코드가 호스트 주소에서 바로 돌아, 4 KiB 매핑 하나하나가 호스트의 `mmap`이기 때문이다(`space.linux.rs`). 이것은 따로 따진다.

**결정 3. 메모리는 Mach의 이름 있는 메모리 항목으로 만든다.**

- 풀은 커널 프로세스가 `MAP_MEM_LEDGER_TAGGED`로 만든 항목들(하나에 4 GiB까지)이다. 커널 프로세스의 발자국에 한 번만 잡히고, 게스트 프로세스는 같은 항목을 매핑해 블록을 격리 칸에 붙인다. 손대지 않은 쪽은 메모리를 쓰지 않는다. 커널이 돌려준 64 KiB 덩어리는 `MADV_ZERO`로 0을 만든 뒤 `MADV_FREE_REUSABLE`로 호스트에 돌려준다. `MADV_ZERO`가 없는 호스트에서는 0을 직접 쓴다. 덩어리를 다시 쓰기 전에 `MADV_FREE_REUSE`로 발자국에 되돌린다(커널은 64 KiB 덩어리마다 쓰기 전에 묻는다, `Pool::parts`).
- 게스트 프로세스의 개인 쪽은 그 프로세스가 `MAP_MEM_LEDGER_TAGGED`로 만든 항목이라 그 프로세스의 것으로 잡힌다. 커널 프로세스도 같은 항목을 매핑해, Windows의 `ReadProcessMemory`처럼 그 쪽을 바로 읽고 쓴다(작업 포트는 옮길 수 없어 쓰지 않는다). 쪽을 버릴 때는 풀과 같이 0을 만들고 돌려준다.
- 항목의 포트는 프로세스를 시작할 때 넘긴다. 커널 프로세스가 받는 포트를 자식의 bootstrap 특수 포트로 두고(`posix_spawnattr_setspecialport_np`), 자식이 그리로 자기의 받는 포트와 개인 쪽의 항목을 보내면 커널 프로세스가 풀의 항목과 진짜 bootstrap 포트를 돌려준다. 채널과 멈춤 선은 지금처럼 POSIX 공유 메모리의 파일 설명자다.

**바로잡음 (2026-12-23).** 위의 돌려주기는 사실과 달랐다. XNU `xnu-12377.1.9`와 `xnu-11417.101.15`의 소스에서 다시 확인했다.

- `MADV_FREE_REUSABLE`은 풀과 개인 쪽에 아무 일도 하지 않고 성공을 돌려준다. 주인이 정해진 객체(`vo_ledger_tag`)를 매핑하면 `vm_map_enter`가 `use_pmap`을 끄고, `vm_map_reusable_pages`는 `use_pmap`이 꺼진 항목을 건너뛴다(`kill_pages = -1`). 쪽은 0이 쓰인 더러운 쪽으로 발자국에 남았다. 그래서 `MADV_FREE`로 바꿨다. 이것은 `use_pmap`을 보지 않고 쪽을 깨끗하게 만들어 비활성 줄로 옮긴다. 호스트는 메모리가 모자랄 때 어디에도 쓰지 않고 가져간다. 그때까지는 메모리와 발자국에 남는다.
- XNU는 익명 객체의 일부 쪽을 사용자 프로그램의 부탁으로 바로 놓아 주지 않는다. `vm_object_range_op`(`UPL_ROP_DUMP`)는 커널 안에서만 부를 수 있고, `MADV_PAGEOUT`은 배포판에서 `ENOTSUP`이다. 바로 놓이는 것은 객체의 마지막 매핑이 없어질 때와, purgeable 객체를 통째로 비울 때(`vm_object_purge`)뿐이다.
- 커널의 쪽 기록이 쓰는 창의 메모리는 그래서 호스트 쪽마다 따로 매핑한다(`mach::own_page`). 돌려줄 때 그 쪽을 새 매핑으로 바꾸면 옛 객체가 없어지고 메모리가 그 자리에서 놓인다. `mincore`로 확인하는 시험이 있다(`window_given_back.rs`).

**결정 4. CI.** macOS 러너에는 Hypervisor.framework가 없으므로 격리 칸이 필요한 시험은 지금의 격리 칸 시험처럼 `Compartment::available()`로 건너뛰고, 그 밖(풀, 창, 채널, 시계, 커널 프로세스의 시작까지)은 macOS 작업에서 돈다. 격리 칸 안에서 앱 코드가 도는 것은 CI가 확인하지 못하고, Apple silicon Mac에서 손으로 확인해야 한다.

**남은 일.** 위의 어느 것도 Mac에서 재지 않았다. 결정 2의 고침과 그 위의 macOS 호스트 코드가 남았다. `/proc/vmallocinfo`로 16 KiB 반올림의 비용, 풀 쪽 사본의 낭비, vkms와 압축 EROFS가 실제로 닿는지를 Mac에서 Android 16과 17 이미지로 확인해 이 항목에 더한다. 4 KiB로 정렬된 앱이 backcompat 모드에서 얼마나 도는지는 Android 16과 17 이미지로 재어 이 항목에 더한다.

출처: [QEMU hvf IPA granule 패치 v5](https://patchew.org/QEMU/20260424000544.9617-1-lucaaamaral@gmail.com/), [applevisor vm.rs](https://docs.rs/crate/applevisor/latest/source/src/vm.rs), [XNU vm_memory_entry.c](https://github.com/apple-oss-distributions/xnu/blob/main/osfmk/vm/vm_memory_entry.c), [XNU vm_map.c](https://github.com/apple-oss-distributions/xnu/blob/main/osfmk/vm/vm_map.c), [XNU posix_shm.c](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/posix_shm.c), [XNU imm_pinned_control_port.c](https://git.saurik.com/apple/xnu.git/blob/HEAD:/tests/imm_pinned_control_port.c), [Enable 16 KB backcompat option](https://source.android.com/docs/core/architecture/16kb-page-size/16kb-backcompat-option), [Support 16 KB page sizes](https://developer.android.com/guide/practices/page-sizes).

## R145. apksim: 커널도 시스템 서비스도 없는 Android 앱 런타임 (2026-12-21)

[apksim](https://apksim.dev/latest/)(`aglose/apksim`, Apache-2.0)이 앱 하나를 쉬게 두면 70 MB라는 말을 듣고 확인했다. Google Android CLI의 `android apksim`(droidsim, R82)과는 다른 프로젝트다. 근거는 사이트의 문서 다섯 쪽(처음, system-design, limitations, performance, license)이고, 직접 돌려 보지는 않았다.

구조:

- 커널도 VM도 없다. macOS(Apple silicon)의 JVM 프로세스 하나가 앱 하나를 돌린다. Linux는 Docker 안에서 화면 없이 돈다. Windows는 말하지 않는다.
- DEX를 클래스가 올라올 때 JVM 바이트코드로 바꿔 HotSpot이 돌린다. ART가 아니다.
- 프레임워크는 Robolectric의 Android 17(API 37) 그대로이고, HWUI, Skia, SQLite도 같은 프로세스에서 돈다.
- system_server가 없다. 앱 밖의 시스템 서비스는 앱 프로세스 안의 Robolectric 흉내가 받는다. `bindService`는 서비스 객체를 그대로 돌려주므로 binder 프로세스 간 통신도 없다.
- 앱의 arm64 `.so`는 자체 ELF 로더가 올리고, bionic 호출을 macOS 호출로 바꾼다. 구현하지 않은 함수가 많고 Vulkan, AAudio, OpenSL ES는 `dlopen`이 NULL이다.
- `android:process`는 무시되고 `sharedUserId`도 무시된다. 다른 앱과 인텐트를 주고받지 않는다.
- 격리는 `sandbox-exec`다. 사이트 스스로 믿을 수 없는 APK를 막는 보안 경계가 아니라고 말한다.
- 안 되는 것: WebView(빈 화면), Flutter, 네이티브 EGL과 GLES, 실제 카메라와 마이크, Play 서비스.

메모리 (M4 Pro, `scripts/bench.py`, 다섯 번의 중간값):

| 경우 | 메모리 |
| --- | --- |
| 작은 Compose 앱, 쉴 때(힙 정리 뒤) | 약 70 MB |
| 미리 띄워 둔 대기 JVM | 약 45 MB(앱과 합쳐 113 MB) |
| 큰 앱(12 MB DEX, SQLite, WebRTC) | 185~245 MB |
| Linux Docker, 쉴 때 | 약 330 MB |

- "쉴 때"는 정의되어 있지 않다. 앱이 그리기를 멈추고 3초 뒤 쓰지 않는 힙을 OS에 돌려준 다음으로 읽힌다.
- 70 MB에는 커널, 시스템 서비스, 다른 앱이 없다. Android 시스템 전체를 흉내로 뺀 숫자이므로 DSA의 앱이 없을 때 100 MiB 미만(NFR-1)과 같은 잣대가 아니다.

DSA와 다른 점: DSA는 진짜 커널, ART, system_server, binder를 쓰고 실제 앱 전부를 목표로 하며, 격리는 SELinux, 격리 칸, AppContainer의 세 겹이다. apksim은 앱 UI와 로직을 빨리 시험하는 개발 도구다.

결정: 구조는 가져오지 않는다. 두 가지는 B9 메모리 확인 때 DSA의 ART 설정과 비교한다. 쉬는 앱의 힙을 몇 초 뒤 OS에 돌려주는 정리, 그리고 비트맵 같은 네이티브 할당을 GC에 알려 비트맵이 많은 목록의 최고 메모리를 낮춘 일(2.6~8.5 GB에서 약 0.5 GB)이다.

## R146. iOS 호스트: WebAssembly 호스트를 네이티브 앱의 WKWebView 안에서, 그리고 WebAssembly 경로의 성능과 격리 (2026-12-21)

**질문.** 소유자가 2026-12-21에 iOS 호스트의 모양을 정했다(INTENT D40). 사이드로딩 JIT 판과 원격 모양(R76 2.4)은 하지 않고, WebAssembly 호스트를 App Store의 네이티브 앱 안(WKWebView)에서 돌려 Android 태스크 하나를 앱 하나처럼 보이게 한다. 이 길이 필요한 속도로 서는지, 넘을 수 없는 한계가 무엇인지, 무엇을 만들어야 하는지 묻는다. 같은 날 소유자의 요청으로 브라우저 호스트와 iOS 앱 호스트에 함께 쓰이는 WebAssembly 경로의 성능을 올릴 길(6절)과, WebAssembly를 격리 칸처럼 쓰는 대응(7절)도 찾았다.

**기준과 방법.** 2026-12-21. 기기에서 실행하지 않았고 코드를 쓰지 않았다. 웹 페이지는 WebFetch로 전체를 열거나(App Review Guidelines, WebKit 블로그의 Safari 26과 27 글, WebKit 버그 300538), 검색 결과의 발췌로 읽었다(그 밖). 근거 표시는 R76과 같다: [문서] 공식 문서, 소스, 버그 트래커, [보도] 포럼과 2차 자료, [추론] 읽은 것에서 이끌어 낸 것. 대상 판은 iOS/iPadOS 26.x(Safari 26.0~26.6)와 Safari 27 베타다.

**읽은 것.**

- App Review Guidelines 2.5.2, 2.5.6, 4.7, 4.7.1~4.7.5: https://developer.apple.com/app-store/review/guidelines/ (2026-12-21에 연 판).
- WebKit 블로그: Safari 26 베타 https://webkit.org/blog/16993/news-from-wwdc25-web-technology-coming-this-fall-in-safari-26-beta/ , Safari 27 베타 https://webkit.org/blog/17967/news-from-wwdc26-webkit-in-safari-27-beta/ , Safari 26.6 https://webkit.org/blog/18178/webkit-features-for-safari-26-6/ , Safari 26.2와 26.4 릴리스 노트(발췌).
- WebKit 소스 `Source/WebKit/Scripts/process-entitlements.sh`(https://webkit.googlesource.com/WebKit/+/45249b19c12d1b35861209062b2b19bc3a714a9c/Source/WebKit/Scripts/process-entitlements.sh), 변경 r164758(https://trac.webkit.org/r164758), WebKit 버그 184485.
- WebKit 버그 300538 Memory64(https://bugs.webkit.org/show_bug.cgi?id=300538), 229559 COOP/COEP의 `SharedArrayBuffer`(https://bugs.webkit.org/show_bug.cgi?id=229559), 215407(사용자 정의 스킴의 교차 요청), 279949(꼬리 호출).
- 수명과 메모리: 보이지 않는 WKWebView의 일시 정지를 설명한 WebKit 버그, Apple 개발자 포럼 64150, 111247(백그라운드 JavaScript), 823061(WebContent jetsam), 795083(iOS 26 사용자 정의 스킴).
- 성능: Jangda 외 "Not So Fast: Analyzing the Performance of WebAssembly vs. Native Code"(USENIX ATC 2019, https://arxiv.org/abs/1901.09056), CheerpX(https://labs.leaningtech.com/cheerpx , https://labs.leaningtech.com/blog/cx-10), container2wasm(https://medium.com/nttlabs/container2wasm-2dd90a18cc9a), FOSDEM 2025 "Running QEMU inside browser" 슬라이드, caniuse의 relaxed SIMD와 꼬리 호출 쪽, R76의 unkernel, v86, Twoyi Web 기록.

### 1. 왜 Safari와 WKWebView는 JIT를 하는가

- [문서] iOS에서 JIT는 코드 서명 권한 `dynamic-codesigning`이 있는 프로세스만 할 수 있다. WebKit의 `process-entitlements.sh`는 iOS 계열에서 WebContent 프로세스(`com.apple.WebKit.WebContent`)에 이 권한을 준다. r164758(2014)이 웹 프로세스에 처음 넣었다. 이 권한은 Apple이 서명한 시스템 프로세스에 붙고 서드파티 앱에는 주지 않는다.
- [문서] WKWebView는 페이지를 앱 프로세스가 아니라 따로 뜬 WebContent 프로세스에서 돌린다. 그래서 앱 자신은 JIT를 못 하지만, 앱이 띄운 웹 콘텐츠의 JavaScript와 WebAssembly는 Safari와 같은 시스템 WebContent 프로세스에서 JIT로 돈다. 2.5.6은 웹을 다루는 앱에 WebKit을 쓰라고 하므로 이 길은 규칙 안이다.
- [추론] WebAssembly의 계층(Safari 26의 제자리 해석기, BBQ, OMG)은 WebContent 안의 JavaScriptCore가 정한다. WKWebView만 다른 설정을 받는다는 기록은 찾지 못했다. 기기에서 계산 시험으로 확인한다. Lockdown 모드에서는 JIT가 꺼진다.

결론: 앱 프로세스에는 JIT가 필요 없다. JIT가 필요한 커널과 게스트 코드의 실행은 모두 WebAssembly이므로 WebContent에서 JIT를 받는다.

### 2. 한계

| 항목 | 찾은 것 | 영향 |
| --- | --- | --- |
| `SharedArrayBuffer`, 스레드 | [문서] WebKit 버그 229559가 COOP/COEP에서 `SharedArrayBuffer`를 켰다(해결). [보도] `WKURLSchemeHandler`의 응답 헤더로 `crossOriginIsolated`가 참이 되는지 공식 기록을 찾지 못했다. iOS 26 초기 베타에서 사용자 정의 스킴과 스크립트가 WebContent를 끝내던 문제는 베타 5에서 고쳐졌다(포럼 795083) | 여러 vCPU와 7절의 프로세스마다 Worker의 전제다. 안 되면 앱 안의 루프백 HTTP 서버로 헤더를 준다 [추론] |
| Memory64와 4 GiB | [문서] WebKit 버그 300538은 2026-12-21에도 `NEW`이고 담당자가 없다. 2026-02-28 댓글은 Memory64가 WebKit에 남은 유일한 5단계 기능이라고 적는다. Safari 27 베타 글에도 없다 | wasm32 메모리 하나는 4 GiB가 상한이다. 7절처럼 프로세스마다 메모리를 나누면 프로세스 하나의 상한이 된다 |
| JSPI | [문서] Safari 27 베타(WWDC26)에서 들어왔다 | unkernel의 작업 전환 전제다. iOS 앱 호스트의 최저 판은 iOS 27이 된다 [추론] |
| WebGPU | [문서] Safari 26에서 iOS와 iPadOS에 나왔다. WKWebView에서도 켜지는지는 블로그가 말하지 않는다 | 브라우저의 Vulkan 경로는 WebGPU 위의 실행기로 정했다(INTENT D40) |
| 저장소 | [추론] WKWebView의 데이터는 앱 컨테이너 안의 `WKWebsiteDataStore`에 남는다. 네이티브 앱이라 `/data`를 앱의 파일로 두고 메시지로 넘기는 길도 있다 | 브라우저 탭처럼 지워질 걱정은 작다 |
| 메모리(jetsam) | [보도] iPhone 17 Pro(12 GB)에서 WebContent가 `ActiveHard` 2048 MB에서 jetsam으로 끝났다는 보고가 하나 있다(iOS 26.3, 포럼 823061). iPad는 더 넉넉하다고 적는다. 공식 기기별 값은 없다 | 4 GiB보다 먼저 닿는 상한이다. iPhone에서는 Android 전체가 약 2 GB 안에 들어야 한다 |
| 화면에 없을 때 | [문서] 보이지 않는 WKWebView의 프로세스는 전력 때문에 일시 정지되고, 뷰 계층에 있으며 화면에 일부라도 보여야 멈추지 않는다(WebKit 버그 설명). [보도] 앱이 백그라운드로 가면 몇 초 뒤 JavaScript가 멈춘다(포럼 64150, 111247) | 앱이 보이는 동안 Android가 켜져 있고, 앱이 뒤로 가면 멈춘다. 브라우저 탭을 닫으면 꺼지는 것과 같은 모양이고 Q18의 결정에 맞는다. 돌아올 때 게스트 시계를 호스트 시계에 맞춘다 |

### 3. App Review

- [문서] 2.5.2는 앱의 기능을 더하거나 바꾸는 코드를 내려받아 실행하는 것을 막는다. 4.7은 바이너리에 없는 "HTML5와 JavaScript 미니 앱과 미니 게임"과, PC 에뮬레이터 앱이 게임을 내려받는 것을 허락한다. 4.7.2는 그 소프트웨어에 네이티브 API를 Apple의 허락 없이 내놓지 못하게 하고, 4.7.4는 제공하는 소프트웨어의 목록과 universal link를, 4.7.1은 신고와 차단 수단을 요구한다.
- [추론] DSA는 Android 시스템 이미지를 WebKit 안에서 돌리고, 사용자가 자기 APK를 넣는다. 가장 가까운 규칙은 "PC 에뮬레이터"다(UTM SE 승인, R76 2.3). 4.7.2 때문에 카메라와 위치는 WebKit의 웹 API(getUserMedia, Geolocation)로 게스트에 잇고, 앱의 네이티브 메시지 다리는 창과 수명 같은 앱 자신의 일에만 쓰는 편이 심사에 안전하다. 승인은 심사 전에 확정할 수 없다.

### 4. 태스크 하나를 앱 하나처럼

- [문서] iPadOS는 `UIScene`마다 창 하나를 준다(R76 2.5, iPadOS 26의 창 모드와 Stage Manager). [추론] Android 태스크마다 `UIScene` 하나를 열고 그 장면이 태스크 하나를 그린다. 장면의 제목과 `NSUserActivity`가 태스크의 이름이다. 장면마다 아이콘은 바꿀 수 없다.
- [추론] 게스트 커널은 하나여야 하므로 커널은 WebContent 하나에 두고, 다른 장면은 그 화면을 받아 그리기만 한다. 보이지 않는 뷰는 멈추므로(2절) 커널을 가진 뷰를 늘 보이는 장면에 붙여 두는 방법(예: 맨 앞 장면으로 옮겨 붙이기)을 정해야 한다. 이것이 이 길의 가장 큰 설계 일이다.
- [추론] 홈 화면: App Intents와 App Shortcuts로 Android 앱마다 "열기" 동작을 내놓는다. 홈 화면 아이콘을 앱이 스스로 만들지는 못하고 사용자가 단축어로 둔다. iPhone은 창이 하나라 앱 안의 태스크 전환기가 필요하다.

### 5. 답

- **이 길은 선다.** [추론] 앱은 JIT가 필요 없고, WebAssembly는 Safari와 같은 WebContent에서 JIT로 돈다. 사이드로딩 없이 App Store로 낼 수 있는 길이다.
- **넘을 수 없는 한계:** wasm32의 4 GiB(WebKit에 Memory64가 없다), iPhone에서 WebContent의 약 2 GB jetsam([보도], 한 건), 앱이 화면에 없으면 Android가 멈춤, 앱 프로세스에서 JIT 불가, 장면마다 아이콘 불가, JSPI 때문에 iOS 27 이상.
- **만들 것:** WebAssembly 호스트(FR-50) 자체, 그것을 싣는 iOS 앱(WKWebView, COOP/COEP를 주는 로컬 스킴이나 루프백 서버, 데이터 저장), 태스크마다 `UIScene`, 커널을 가진 WebContent 하나와 화면을 나눠 받는 장면들, App Intents로 앱마다 열기, iPhone의 태스크 전환기, 4.7.1과 4.7.4의 목록과 신고 수단.
- **첫 실험(기기에서):** WKWebView에서 `crossOriginIsolated`, `WebAssembly.Suspending`, WebGPU가 있는지, wasm 계산의 속도가 Safari와 같은지, 메모리를 늘려 jetsam이 오는 값을 iPhone과 iPad에서 잰다.

### 6. WebAssembly 경로의 성능을 올리는 길 (브라우저와 iOS 앱 공통)

#### 6.1 게스트 기계어를 어떻게 돌리나

| 방식 | 예 | 찾은 수치 |
| --- | --- | --- |
| 해석 | unkernel의 kwemu(aarch64 사용자 공간을 커널 안에서 해석, R76 3.1) | [보도] 시스템 콜 경로는 빠르다(fork+exit+wait 약 57~60 µs, 네이티브 약 70~73 µs). 순수 계산은 "더 느리다"고만 적고 배수는 없다 |
| 실행 중 번역(게스트 코드를 wasm 모듈로 만들어 엔진의 JIT에 넘김) | CheerpX/WebVM(해석기와 JIT 두 단, 뜨거운 x86 코드를 새 wasm 모듈로), v86(x86을 실행 중 wasm으로), QEMU-wasm(TCG가 wasm을 만듦, container2wasm의 `--to-js`) | [문서] CheerpX와 v86의 네이티브 대비 공식 배수를 찾지 못했다. [보도] FOSDEM 2025 슬라이드는 QEMU의 wasm 백엔드가 다른 백엔드보다 느리다고 적는다. CheerpX는 32비트 x86만 돈다는 포럼 답이 있다. Blink(blinkenlights)의 wasm 수치는 찾지 못했다 |
| 미리 번역(빌드 때나 설치 때 한 번) | Twoyi Web(런타임을 wasm으로 컴파일, R76 3.1), 이 절의 제안 | [보도] Twoyi Web은 부팅을 30초에서 1초로 줄였다고 적는다. 계산 속도 수치는 없다 |
| 비교 기준: 처음부터 wasm으로 컴파일한 코드 | SPEC CPU | [문서] Jangda 외 2019: Chrome에서 평균 1.55배, Firefox에서 1.45배 느리다. 다시 잰 결과는 24개 중 13개가 10% 안이다 |

[추론] 컴파일러가 처음부터 wasm으로 만든 코드가 약 1.5배이고, 번역 경로가 닿을 수 있는 하한이다. 해석은 그보다 훨씬 느리다(배수를 1차 자료로 확인하지 못했다). 계산이 많은 Android 코드(ART가 만든 코드, `.so`)를 해석으로 두면 앱 속도가 서지 않는다.

#### 6.2 Android 코드를 미리 wasm으로

- [추론] Android의 기계어는 세 곳에서 온다. 시스템 이미지(`/system`의 `.so`, 부트 이미지의 ART AOT 코드), 앱의 `.so`, ART가 설치 때(dex2oat) 또는 실행 중(JIT) 만드는 코드다.
  1. **시스템 이미지:** 빌드 때 arm64 `.so`와 부트 이미지를 wasm 모듈로 번역해 함께 싣는다. 모든 사용자가 같은 것을 받으므로 CI에서 한 번이다.
  2. **앱의 `.so`:** 설치 때 한 번 번역하고, 컴파일된 모듈을 캐시한다. 다음 실행부터는 번역도 컴파일도 없다.
  3. **ART:** 가장 큰 지렛대는 dex2oat에 wasm 백엔드를 두어 dex를 바로 wasm으로 만드는 것이다. arm64 기계어를 거쳐 다시 번역하는 것보다 정보(타입, 제어 흐름)가 많이 남는다. ART의 JIT는 끄고 설치 때 AOT로 만든다.
  4. 남는 것(자기 수정 코드, 미리 번역하지 못한 경로)은 해석기나 실행 중 번역으로 받는다.
- [추론] 간접 분기와 함수 포인터는 모듈 사이의 `call_indirect`와 테이블로 잇는다. 게스트 주소에서 wasm 함수로 가는 표가 미리 번역의 핵심 일이다.

#### 6.3 필요한 WebAssembly 기능과 엔진의 상태

| 기능 | 왜 | Chrome | Firefox | Safari |
| --- | --- | --- | --- | --- |
| SIMD(128비트) | NEON 번역, 코덱, 그래픽 | 있음 | 있음 | 있음 |
| relaxed SIMD | NEON의 일부(FMA 등)를 빠르게 | 있음 [보도] | 확인하지 못함 | Technology Preview에 들어감, 출시 판 확인 못함 [보도] |
| 스레드, 공유 메모리, 원자 연산 | 여러 vCPU, `futex`, 7절의 시스템 콜 | 있음(COOP/COEP 필요) | 있음(같음) | 있음(같음, 버그 229559) |
| Memory64 | 4 GiB 넘는 메모리 | 133 [R76] | 134 [R76] | 없음(버그 300538) |
| 꼬리 호출 | 번역된 블록 사이를 스택 없이 이음 | 있음 [보도] | 있음 [보도] | 확인하지 못함(2024 버그 279949) |
| JSPI | 커널의 작업 전환 | 137 [R76] | 153 [R76] | 27 베타 [문서] |
| 예외 처리(exnref) | 시그널, `longjmp` | 있음 | 있음 | 18.4 [보도] |
| multi-memory | 7절의 공유 메모리 | 있음 | 있음 | 있음(버그 300538 댓글) [문서] |
| 분기 힌트 | 번역기가 아는 빈도를 엔진에 넘김 | 확인하지 못함 | 확인하지 못함 | 확인하지 못함 |
| wasm GC | 엔진 GC. ART의 GC와 맞지 않아 쓰지 않는다 [추론] | 있음 | 있음 | 있음 |

#### 6.4 GPU

- [추론] WebGPU의 컴퓨트 셰이더는 그래픽(Q19) 말고도 코덱 후처리나 ML 연산을 받을 수 있다. Vulkan 경로는 INTENT D40의 결정(WebGPU 위의 실행기)을 따른다.

#### 6.5 먼저 할 것

1. **빌드 때와 설치 때의 미리 번역(6.2)과 컴파일된 모듈 캐시.** 해석 대비 차이가 가장 크고, 세 엔진과 iOS 앱에서 같은 방법이다.
2. **dex2oat의 wasm 백엔드.** Android 앱 코드 대부분이 dex이므로 앱 속도의 대부분이 여기서 정해진다.
3. **프로세스마다 Worker와 인스턴스(7절).** 여러 코어와 격리를 함께 준다. WKWebView에서 COOP/COEP가 되는지가 전제다.
4. **NEON을 wasm SIMD로 번역.** 그다음이 relaxed SIMD다.
5. 꼬리 호출과 분기 힌트는 엔진 지원이 확인된 뒤에 쓴다.

첫 측정: 같은 C 시험(예: CoreMark)을 (가) 처음부터 wasm으로 컴파일, (나) arm64로 컴파일해 kwemu로 해석, (다) arm64를 미리 wasm으로 번역해 Chrome, Firefox, Safari, iOS의 WKWebView에서 잰다. 세 값의 배수가 위 순서를 확인한다.

### 7. WebAssembly를 격리 칸처럼 쓰기

소유자의 틀(2026-12-21): WebAssembly를 일종의 하이퍼바이저로 본다. D1의 구조에서 WHP와 Hypervisor.framework 격리 칸이 하는 일을 WebAssembly 인스턴스가 맡는다. 진짜 커널(wasm으로 빌드한 커널)이 커널 인스턴스(커널 프로세스 자리)이고, 게스트 프로세스마다 자기 Worker와 인스턴스와 선형 메모리를 가지며, 모든 시스템 콜이 커널 인스턴스로 간다. 아래는 모두 [추론]이며 기능의 존재는 6.3의 근거를 따른다.

| 격리 칸의 일 | WHP/HVF에서 | WebAssembly에서 | 비용 |
| --- | --- | --- | --- |
| 메모리 격리 | 2단계 페이지 표. 칸은 붙여 준 메모리만 본다 | 인스턴스의 선형 메모리. 번역된 코드는 자기 메모리 밖을 주소로 가리킬 수 없다(경계 검사, 64비트 엔진은 가드 영역) | 거의 없다. wasm32는 가드 영역으로 검사를 없앤다. Memory64는 명시 검사가 붙는다 |
| 시스템 콜 잡기 | `syscall`이 칸 밖으로 나간다(VM exit) | 번역기가 `svc #0`을 커널로 가는 호출로 바꾼다. 프로세스 Worker가 공유 메모리의 요청 칸에 쓰고 `Atomics.notify`, 커널 쪽은 `Atomics.wait`나 JSPI로 받는다 | 호출마다 스레드 사이 깨우기 한 번. 수 µs로 본다(측정 전). 같은 Worker 안의 직접 호출로 바꾸면 줄지만 그러면 커널 상태와 프로세스가 같은 스레드에 묶인다 |
| 페이지 매핑(`mmap`, `mprotect`) | 커널이 칸의 페이지 표를 바꾼다 | 선형 메모리 안에는 페이지 표가 없다. `mmap`은 선형 메모리 안의 범위를 커널이 할당해 주는 것으로, `mprotect`는 번역기가 접근마다 검사하거나(느림) 무시한다 | 쓰기 금지와 실행 금지를 하드웨어로 지킬 수 없다. 프로세스 안의 보호(가드 페이지, W^X)는 번역기의 검사로만 된다 |
| 프로세스 사이 공유 페이지(binder, memfd, ashmem 자리, 그래픽 버퍼) | 같은 호스트 페이지를 두 칸에 붙인다 | **할 수 없는 것:** 한 선형 메모리의 일부만 다른 인스턴스와 나누기. 우회: (가) 공유 `SharedArrayBuffer` 메모리 하나를 multi-memory의 둘째 메모리로 모든 프로세스에 붙이고 공유 페이지는 거기서만 할당한다. 번역기가 공유 주소 범위의 접근을 둘째 메모리로 보낸다. (나) binder는 커널이 복사한다(진짜 binder도 한 번 복사한다) | (가)는 공유 영역 안에서는 프로세스 사이 격리가 없어진다(공유 페이지를 받은 프로세스만 그 범위를 쓰도록 번역기가 검사해야 한다). 접근마다 범위 판정이 붙는다. (나)는 큰 버퍼에서 복사 비용 |
| `fork`와 COW | 칸의 페이지 표를 복사하고 쓰기 때 페이지를 나눈다 | 선형 메모리에는 COW가 없다. 우회: 새 Worker와 인스턴스를 만들고 메모리를 통째로 복사한다. Android는 zygote에서 `fork`하므로 이것이 앱 시작 비용이 된다. 더 나은 길은 zygote의 공통 부분(부트 이미지, 프레임워크)을 읽기 전용 공유 메모리에 두고 앱 고유 부분만 복사하는 것이다 | 통째 복사는 zygote 크기(수십~수백 MB)만큼 시간과 메모리. 공유 영역을 쓰면 복사가 줄지만 위의 공유 메모리 규칙을 따른다 |
| 시그널 | 커널이 칸의 레지스터를 바꿔 처리기로 보낸다 | 번역된 코드가 블록 경계(루프 뒤, 호출 앞)에서 대기 시그널 표시를 확인한다. 동기 시그널(SIGSEGV)은 번역기의 검사가 만든다 | 블록마다 검사 한 번. 무한 루프 안에서도 시그널이 닿게 하려면 루프 뒤 검사가 필요하다 |
| 타이머, 선점 | 호스트 타이머가 칸을 멈춘다 | Worker를 밖에서 멈출 수 없다. 위 시그널 검사와 같은 지점에서 커널이 정한 시간 조각을 확인한다. 시계는 `performance.now()` | 선점은 협조식이다. 정밀도는 브라우저가 정한다(교차 출처 격리 때 더 정밀) |
| 호스트 파일 `mmap` | 호스트 파일 페이지를 칸에 붙인다(캐시 하나, D11) | **할 수 없는 것:** 파일을 선형 메모리에 매핑하기. 우회: 커널이 읽어 복사한다. 시스템 이미지는 6.2대로 미리 번역한 모듈과 읽기 전용 공유 메모리로 둔다 | 캐시가 둘이 된다(브라우저의 저장소 캐시와 커널의 페이지 캐시). D11의 "캐시 하나"는 이 호스트에서 서지 않는다 |
| 메모리 돌려주기 | 페이지를 칸에서 떼고 호스트에 돌려준다 | **할 수 없는 것:** 선형 메모리 줄이기. 우회: 프로세스가 끝나면 인스턴스를 버려 그 메모리를 통째로 돌려준다. 오래 사는 프로세스의 빈 페이지는 돌려줄 수 없다(`memory.discard` 제안은 표준이 아니다) | 쉬는 메모리 목표(D8)는 프로세스를 끝내는 것으로만 맞춘다. Android의 lmkd가 이 역할을 한다 |
| 커널과 호스트 사이(AppContainer 자리) | 낮은 권한 토큰 | 브라우저 샌드박스와 WebContent 프로세스 샌드박스 | 오히려 강하다 |

정리: 메모리 격리, 시스템 콜 전달, 시그널, 타이머는 번역기가 맡으면 선다. 넘을 수 없는 것은 선형 메모리의 일부 공유, 파일 매핑, 메모리 줄이기 세 가지이고, 공유 메모리 하나(multi-memory)와 복사와 인스턴스 버리기로 우회한다. 그 값은 `fork` 비용(zygote 복사), 공유 영역 안의 격리 약화, 캐시 두 벌이다. 그래서 6.2의 미리 번역은 시스템 이미지를 읽기 전용 공유 메모리에 두는 설계와 함께 해야 `fork`와 메모리가 선다.

### 8. WebGPU에 대응하지 않는 Vulkan 기능과 그 처리 (브라우저 호스트)

게스트는 Vulkan을 낸다(D4). 브라우저 호스트에는 Vulkan이 없으므로, 호스트 쪽에 WebGPU 위의 Vulkan 실행기가 필요하다. iOS 앱 호스트는 9절의 네이티브 경로로 이 문제를 피한다.

**읽은 것.** Android Vulkan Profiles(옛 Android Baseline Profile) 안내 https://developer.android.com/ndk/guides/graphics/android-baseline-profile (2026-12-21에 연 판. AVP 2021, 2022, 2025와 2025년 10월 기준 기기 비율 95.5%, 86.5%, 80.1%), 프로필 원문 `VP_ANDROID_vulkan_profile_2025.json`(KhronosGroup/Vulkan-Profiles, 열지 않았다), WebGPU 명세 https://www.w3.org/TR/webgpu/ (앞 100,000자를 열었다: `GPUFeatureName` 25개, 즉시 데이터 `maxImmediateSize` 기본 64바이트, `maxBindGroups` 기본 4, 단계당 샘플 텍스처 16, 질의는 가림과 타임스탬프뿐), wgpu의 `FeaturesWGPU` 문서(push constant와 바인딩 배열은 네이티브 전용), Unity의 WebGPU 한계 문서(비동기 컴퓨트 없음, wave intrinsics와 Int64 없음). gpuweb 이슈, WGSL 명세 전문, Android 15/16 최소 프로필 원문은 열지 못했다.

| Vulkan 기능 (출처) | WebGPU에 | 처리 | 비용 |
| --- | --- | --- | --- |
| SPIR-V 셰이더 | WGSL만 받는다 [문서] | 호스트가 SPIR-V를 WGSL로 바꾼다(naga나 Tint). 파이프라인을 만들 때 한 번, 캐시 | 변환 시간. 아래 셰이더 기능이 막히면 그 파이프라인은 만들 수 없다 [추론] |
| 셰이더의 포인터 인자, 64비트 정수와 실수, int8 | 없음 [추론, WGSL] | int64는 두 개의 u32로 낮춘다. f64는 낮추지 않는다. 게스트 장치에서 `shaderInt64`, `shaderFloat64`를 끈다 | int64 연산 몇 배. f64 쓰는 앱은 실패하지만 Android 프로필은 f64를 요구하지 않는다 [추론] |
| int16, float16 (AVP 2022 `shaderInt16`) | `shader-f16` 선택 기능, int16 없음 [문서] | f16은 기능이 있으면 그대로, int16은 32비트로 넓힌다 | 레지스터와 대역폭 손해, 동작은 같다 [추론] |
| subgroup 연산 | `subgroups` 선택 기능 [문서] | 있으면 대응, 없으면 게스트에 subgroup 속성을 최소로 알린다 | 없음 |
| specialization constants | WGSL의 `override` [추론] | 대응한다 | 없음 |
| push constants | 즉시 데이터 64바이트(`maxImmediateSize`) [문서] | 64바이트 안은 그대로, 넘으면 작은 uniform 버퍼로 바꾼다. Vulkan의 최소는 128바이트라 게스트에 128을 알리고 64를 넘는 부분을 버퍼로 | 그리기마다 버퍼 쓰기 한 번 [추론] |
| 기하 셰이더, 테셀레이션 | 없음 [문서, 명세는 정점, 조각, 컴퓨트만] | 게스트 장치에서 `geometryShader`, `tessellationShader`를 끈다. Android 프로필은 둘을 요구하지 않는다 [추론]. 컴퓨트로 흉내는 가능하나 하지 않는다 | 쓰는 앱(주로 PC 이식 게임)은 다른 경로로 가거나 실패 |
| descriptor indexing, bindless, update-after-bind | 없음. 바인드 그룹 4개, 단계당 텍스처 16 [문서] | 게스트에 `descriptorIndexing`를 알리지 않고 Vulkan 최소 한도(셋 4, 텍스처 16 근처)를 알린다. 셋은 바인드 그룹으로, 갱신은 그룹 다시 만들기로 | 그룹을 자주 다시 만들면 CPU 비용. 큰 bindless 엔진은 실패 [추론] |
| 여러 큐, 타임라인 세마포어, 펜스 | 큐 하나, `onSubmittedWorkDone` [문서] | 게스트에는 그래픽 큐 하나만 알린다. 세마포어와 펜스는 큐 하나의 순서와 완료 알림으로 흉내 | 비동기 컴퓨트 겹치기를 잃는다 |
| host-visible, coherent, 계속 매핑된 메모리 | `mapAsync`로만, 매핑 중에는 GPU가 못 씀 [문서] | 게스트 쪽 메모리는 호스트 복사본(그림자)을 두고, 제출 때 바뀐 범위를 `writeBuffer`로 올린다. 읽기는 제출 뒤 `mapAsync`로 내려 받는다 | 제출마다 복사. gfxstream도 원격에서 같은 일을 한다 [추론] |
| 외부 메모리(AHardwareBuffer, AVP 2022) | 없음 [추론] | 호스트 실행기 안의 버퍼로 바꿔 같은 프로세스 안에서만 나눈다. 카메라와 동영상 버퍼는 복사 | 큰 프레임마다 복사 |
| 렌더 패스, 서브패스, 입력 첨부 | 렌더 패스는 있고 서브패스는 없다 [추론] | 서브패스마다 패스 하나로 나누고 입력 첨부는 텍스처 읽기로 | 타일 GPU의 메모리 대역폭 이득을 잃는다 |
| dynamic rendering, 동적 상태 | 파이프라인에 고정 [추론] | 상태 조합마다 파이프라인을 만들어 캐시 | 처음 그릴 때 끊김, 메모리 |
| ASTC, ETC2 (AVP 2021) | 선택 기능 [문서] | 있으면 그대로, 없으면(데스크톱 GPU) 업로드 때 CPU나 컴퓨트로 풀어 RGBA로 | 메모리 4~8배, 업로드 시간 [추론] |
| 깊이 형식, sRGB, 많은 색 형식(AVP 2025) | 대부분 있음, 나머지는 `texture-formats-tier1/2` [문서] | 없는 형식은 게스트에 지원하지 않는다고 알린다 | 없음 |
| MSAA | 1과 4 [추론] | 게스트에 1, 4만 알린다. `sampleRateShading`(AVP 2021)은 WGSL `@interpolate(sample)`로 [추론] | 없음 |
| 이방성 필터, 큐브 배열 | 있음 [추론] | 대응 | 없음 |
| 테두리 색 샘플러 | 없음 [추론] | 셰이더에서 좌표를 검사해 색을 넣는다 | 샘플마다 비교 |
| 가림 질의, 타임스탬프 | 있음, 타임스탬프는 선택 [문서] | 대응 | 없음 |
| 파이프라인 통계 질의 | 없음 [문서] | 알리지 않는다 | 없음 |
| 간접 그리기, multi-draw indirect, draw count | 간접 하나씩, `indirect-first-instance` 선택 [문서] | 여러 그리기는 루프로 나누고, draw count는 최대 수만큼 그리고 컴퓨트로 남는 것을 0으로 | CPU 호출 수 |
| robustness | WebGPU가 항상 경계 검사 [추론] | 게스트에 `robustBufferAccess`를 알린다 | 이미 포함 |
| YCbCr 변환(카메라, 동영상) | 없음 [추론] | 셰이더에서 YUV를 RGB로 | 샘플마다 몇 연산 |
| protected memory | 없음 | 알리지 않는다. DRM 동영상의 보호 경로는 이 호스트에서 서지 않는다 | 보호 콘텐츠 재생 불가 |
| pipeline cache | 엔진 내부 캐시만 [추론] | 게스트의 캐시 데이터는 받아 두되 쓰지 않는다. 호스트가 WGSL과 파이프라인 설명을 저장소에 캐시 | 첫 실행이 느리다 |

**어떤 앱이 될까 [추론].** Android UI(HWUI와 Skia의 Vulkan 백엔드)와 ANGLE을 거친 GLES 앱은 위의 Android 프로필 기능만 쓰고, 막히는 것은 서브패스와 외부 메모리의 비용뿐이라 동작할 것으로 본다. 흔한 게임 엔진(Unity, Unreal 모바일)은 Android 프로필에 맞추고 기하 셰이더와 bindless 없이도 도는 경로가 있으므로 대부분 동작할 것으로 본다. 안 되는 것: 기하 셰이더나 테셀레이션을 필수로 쓰는 앱, 큰 bindless 엔진, f64 셰이더, 보호 동영상(DRM L1). 비율은 측정 없이는 말할 수 없다. 권고: 브라우저 호스트는 위 표대로 "Android Vulkan Profile 2022 수준까지 대응, 그 밖은 알리지 않기"로 하고, 실행기는 core의 OS 중립 코드로 둔다(INTENT D40, 2026-12-21 소유자 결정).

### 9. iOS: 그래픽은 WebAssembly를 거치지 않는다

iOS 앱은 네이티브이므로 호스트 렌더러를 앱 프로세스에서 네이티브로 돌릴 수 있다. 게스트(WebContent의 wasm)는 Vulkan 스트림을 내보내기만 하고, 앱이 gfxstream 렌더러와 MoltenVK(Vulkan을 Metal 위에서)로 각 태스크의 `UIScene`의 `CAMetalLayer`에 직접 그린다. WebGPU의 빈칸(8절)이 없다.

- **JIT가 필요 없다.** [문서] MoltenVK 사용 안내는 비공개 API를 쓰지 않아 App Store를 포함한 모든 배포 경로와 맞는다고 적는다(https://skia.googlesource.com/external/github.com/KhronosGroup/MoltenVK/+/HEAD/Docs/MoltenVK_Runtime_UserGuide.md). SPIR-V는 실행 중 MSL로 바꾸고, MSL은 Metal의 공개 API가 시스템 컴파일러 서비스로 컴파일한다 [추론]. 셰이더는 앱 프로세스가 만드는 기계어가 아니라 GPU 코드이므로 JIT 권한과 무관하다 [추론]. App Review가 이것을 2.5.2로 보는지는 찾지 못했다. MoltenVK를 쓰는 게임과 에뮬레이터가 App Store에 있다는 것이 간접 근거다 [보도 수준, 개별 확인 안 함].
- **어려운 곳은 다리다.** Vulkan 스트림과 버퍼가 WebContent 프로세스(앱 밖)에서 앱으로 가야 한다.

| 길 | 찾은 것 | 판단 |
| --- | --- | --- |
| `WKScriptMessageHandler`, `WithReply` | [보도] 2015년 측정에서 왕복 약 3~7 ms(iPhone 5~시뮬레이터, blog.persistent.info). [보도] Apple 포럼 830260: ArrayBuffer를 Swift로 바로 넘기는 API가 없고 base64가 흔한 우회이며, Apple의 답은 "지금은 없다" | 큰 데이터에 맞지 않는다. 수명과 창 같은 작은 제어 메시지에만 |
| `WKURLSchemeHandler` | [문서] 응답 본문은 조금씩 보낼 수 있다. [보도] 2020 WebKit 버그 205685: 사용자 정의 스킴으로 blob 본문을 올리면 UI 프로세스가 죽었다(고쳐졌는지 확인 못함). `fetch`의 `ReadableStream` 업로드 지원은 확인 못함 | 앱에서 게스트 쪽(내려가는 방향)은 된다. 올라가는 방향은 확인이 필요 |
| 루프백 WebSocket(앱의 Network.framework 리스너) | [추론] 앱이 포그라운드일 때 `127.0.0.1` 리스너는 공개 API로 된다. WebSocket은 이진 프레임을 양방향으로 흘린다. 커널 소켓 복사 두 번 | **권고.** 대역폭은 수 GB/s 단위로 본다(측정 전). gfxstream이 원래 소켓 위의 스트림이라 모양이 맞는다 |
| WebTransport | [보도] Safari 26.4에 들어왔다(9to5Mac). 로컬 서버에 인증서가 필요하다 [추론] | 루프백에서는 WebSocket보다 나을 것이 없다 |
| 앱과 WebContent 사이 공유 메모리(IOSurface, XPC) | [추론] WKWebView에는 앱이 WebContent와 메모리를 나누는 공개 API가 없다. WebContent는 시스템이 띄우는 XPC 서비스라 앱이 끼어들 수 없다. 찾은 Apple 문서와 포럼에서 그런 API를 보지 못했다 | 없다고 본다. 복사가 남는다 |
| 화면을 되돌려 받기 | 필요 없다 | 앱이 자기 창에 직접 그린다. WebContent 쪽에는 화면이 없다 |

- **비용.** [추론] 게스트의 Vulkan 명령 스트림은 보통 프레임당 수백 KB이고, 큰 것은 텍스처와 버퍼 업로드다. 그것들은 소켓으로 한 번 복사된다. 앱이 내려받는 그림자 메모리(8절)는 필요 없고, gfxstream의 원래 원격 규칙을 그대로 쓴다.
- **브라우저 호스트도 같은 것을?** [추론] 작은 네이티브 도우미(Windows와 macOS와 Linux의 로컬 프로그램)가 루프백 WebSocket으로 같은 렌더러를 돌리면 된다. 하지만 그 도우미를 설치할 수 있는 사용자라면 DSA 네이티브 호스트를 설치하는 편이 낫고, 도우미의 창은 브라우저 밖의 창이 된다. 그래서 브라우저 호스트는 8절(WebGPU)이 기본이고, 도우미는 하지 않는 것을 권한다.
- **권고:** iOS는 루프백 WebSocket과 앱 안의 gfxstream 렌더러와 MoltenVK. 제어 메시지는 `WKScriptMessageHandlerWithReply`. 이 경로에서는 WebGPU 위의 Vulkan(INTENT D40)이 iOS에 걸리지 않는다.

### 10. wasm을 하이퍼바이저답지 않게: 격리 칸 자리만 wasm에 (소유자의 틀, 2026-12-21)

소유자의 말: "하이퍼바이저처럼 쓴다는 게 VM을 얹어 놓자는 게 아니다. 우리가 하이퍼바이저를 하이퍼바이저답지 않게 쓰는 것처럼 iOS에서는 wasm을 그렇게 쓰면 안 되냐." D1에서 WHP와 Hypervisor.framework는 게스트 프로세스의 코드를 고치지 않고 돌리고 시스템 콜을 잡는 프로세스마다의 칸일 뿐이고, 커널, 메모리, 파일, 장치, 렌더러는 호스트의 보통 코드다. iOS에서 wasm에 같은 자리만 준다: 게스트 프로세스의 코드(wasm으로 번역해 WebContent의 JIT가 돌린다)와 그 시스템 콜을 커널 호출로 바꾸는 일. 커널 프로세스, 파일, 장치, 렌더러는 앱 안의 네이티브 코드(미리 컴파일, JIT 불필요)로 둔다. 시스템 전체를 wasm 안에서 흉내 내지 않는다. 7절의 대응표는 이 자리에서도 그대로 쓰이고, 바뀌는 것은 커널이 어디 있느냐다.

**쟁점.** 칸은 WebContent 프로세스에, 커널과 렌더러는 앱 프로세스에 있다. 복사는 메모리를 두 배로 만들고(쉴 때 100 MiB 미만이 목표, NFR-1), 소유자는 복사를 받아들이지 않는다. 복사 없는 길을 찾았다.

| 물음 | 찾은 것 | 답 |
| --- | --- | --- |
| 앱 프로세스 안에서 wasm이나 JS를 JIT할 수 있나 | [보도] JavaScriptCore 프레임워크(`JSContext`)는 앱 프로세스에서 JIT 없이 돈다. Lucid 기술 블로그(2019), dev.to(2020), Apple 포럼 746159의 답이 모두 WKWebView로 옮기라고 한다. 측정은 JIT 없을 때 약 7.5배 느림(한 측정), Lockdown 모드 약 3분의 1. 앱에 주는 JIT 권한은 없다(1절) | **안 된다.** 앱 프로세스에서 게스트 코드를 빠르게 돌릴 길은 없다. 칸은 WebContent에 있어야 한다 |
| 앱과 WebContent가 메모리를 나눌 수 있나 | [문서] `WKJSScriptingBuffer`(WebKit 버그 307759 "Promote _WKJSBuffer to API", 2026-02 해결)가 Swift가 정의한 버퍼를 WebView의 JS에 보이게 한다. [보도] Apple 포럼 830260의 엔지니어는 JS에서 Swift로 ArrayBuffer를 넘기는 길은 "지금은 없다"고 답했다. 이 버퍼가 복사 없는 공유 메모리인지, 쓰기가 앱에 바로 보이는지, `SharedArrayBuffer`로 wasm 메모리에 붙일 수 있는지는 문서를 찾지 못했다. IOSurface나 XPC로 WebContent와 메모리를 나누는 공개 API는 찾지 못했다 [추론, 없다고 본다] | **열린 물음.** `WKJSScriptingBuffer`가 공유 매핑이면 길이 생긴다. 첫 실험 대상이다 |
| 커널을 WebContent 안에 둘 수 있나 | [추론] 커널을 wasm으로 빌드해 같은 WebContent에서 돌리면(커널 인스턴스와 프로세스 인스턴스가 같은 `SharedArrayBuffer`와 Atomics로 이어짐, 7절) 시스템 콜, 페이지, binder, `fork`가 모두 한 프로세스 안에 머문다. 이때 커널 코드는 JIT를 받는다 | **된다.** 대신 커널은 앱의 네이티브 코드가 아니라 wasm이다. 소유자가 말한 "커널은 네이티브"와 어긋나지만, 프로세스 경계에서 복사를 없애는 유일한 확인된 길이다 |
| 그러면 무엇이 경계를 넘나 | [추론] 장치(소리, 카메라, 위치는 4.7.2 때문에 웹 API로 WebContent 안에서 처리 가능, 3절)와 GPU뿐이다. GPU는 9절처럼 네이티브 렌더러가 GPU 메모리(텍스처, 버퍼)를 갖고, 경계를 넘는 것은 명령 스트림과 업로드뿐이다. 업로드된 데이터는 GPU 메모리로 가고 WebContent 쪽 원본은 게스트가 놓으면 사라지므로 상시 두 벌이 아니다 | 경계를 넘는 것은 작은 명령 스트림과 한 번 지나가는 업로드다. 상주 메모리는 두 배가 되지 않는다 |
| 파일 | [추론] `/data`와 시스템 이미지를 WebContent 쪽 커널이 읽어야 한다. 앱의 파일을 `WKURLSchemeHandler`로 내려 주면 복사다. 시스템 이미지는 미리 번역한 wasm 모듈로 WebKit 캐시에, `/data`는 WebKit 저장소(OPFS)에 두면 경계를 넘지 않는다 | 파일은 WebContent 쪽 저장소에 둔다. D11의 "캐시 하나"는 이 호스트에서는 WebKit 저장소 하나다 |

**주의.** [보도] WebKit 버그 324968(2026-09-23, 한 건, 확인 안 됨)은 iOS 27에서 일반 http로 낸 페이지가 JIT 없이 돈다고 적는다(스칼라 루프 4~5배, 계산 많은 코드 20~60배 느림). 칸의 페이지는 https나 보안 컨텍스트로 인정되는 사용자 정의 스킴으로 내야 한다. 루프백 `http://127.0.0.1`은 피한다(9절의 WebSocket은 `wss`나 사용자 정의 스킴으로 다시 확인해야 한다).

**답.**
- 된다: wasm은 격리 칸 자리만 맡고(게스트 코드 실행과 시스템 콜 잡기), WebContent의 JIT를 받는다.
- 안 된다: 앱 프로세스 안의 JIT, 앱과 WebContent 사이의 확인된 공유 메모리.
- 복사 없는 설계는 둘 중 하나다. (가) `WKJSScriptingBuffer`가 공유 매핑으로 확인되면 커널을 앱의 네이티브 코드로 두고 시스템 콜과 페이지를 그 버퍼로 주고받는다. (나) 아니면 커널을 wasm으로 같은 WebContent에 두고, 경계는 GPU 명령 스트림과 업로드만 넘는다(렌더러는 네이티브, GPU 메모리는 렌더러의 것).
- 권고: 첫 실험은 `WKJSScriptingBuffer`가 공유 매핑인지(앱이 쓴 값이 JS에 복사 없이 보이는지, 반대 방향은 되는지)다. 결과가 나오기 전까지 설계는 (나)를 기준으로 하고, core의 커널 코드를 네이티브와 wasm 둘 다로 빌드할 수 있게 둔다(D40의 "순서와 무관한 core 설계").

**확인하지 못한 것.** WKWebView의 WebAssembly 계층이 Safari와 같다는 1차 자료, `WKJSScriptingBuffer`의 메모리 의미와 판, 사용자 정의 스킴 응답의 COOP/COEP가 격리를 주는지, WKWebView의 WebGPU, 기기별 jetsam 값, CheerpX·v86·QEMU-wasm·Blink(blinkenlights)의 네이티브 대비 배수, Safari의 relaxed SIMD와 꼬리 호출 출시 판, 세 엔진의 분기 힌트, 7절의 시스템 콜 왕복과 `fork` 비용(측정 전).

### 11. 브라우저에서 WebGPU와 WebGL 말고 GPU로 가는 길이 있는가 (2026-12-21)

**질문.** 소유자는 8절의 빈칸(WebGPU에 없는 Vulkan 기능)을 피할 다른 출구가 있는지 확인만 하라고 했고, 기대하지 않는다고 했다. Chrome, Edge, Firefox, Safari의 웹 페이지가 WebGPU와 WebGL 밖에서 GPU에 닿는 길을 찾았다. 기기에서 실행하지 않았다.

**읽은 것.** WebGPU 명세 https://www.w3.org/TR/webgpu/ (앞 100,000자: `GPUFeatureName` 25개), WebNN 명세 https://www.w3.org/TR/webnn/ (앞 100,000자), Chrome의 Isolated Web Apps 소개 https://developer.chrome.com/docs/iwa/introduction , MDN의 네이티브 메시징 https://developer.mozilla.org/en-US/docs/Mozilla/Add-ons/WebExtensions/Native_messaging . WebCodecs와 WebXR의 명세는 열지 않았다.

| 길 | 판단 | 근거 |
| --- | --- | --- |
| WebGPU의 선택 기능 | 같은 API 안의 확장이다. 새 출구가 아니다. 명세의 25개 가운데 `shader-f16`, `subgroups`, `subgroup-size-control`, `clip-distances`, `dual-source-blending`, `primitive-index`, 압축 텍스처 계열(`texture-compression-bc`, `etc2`, `astc`), `texture-formats-tier1/2`, `float32-filterable` 등이 8절의 빈칸 일부(f16, subgroup, ASTC와 ETC2, 형식)를 메운다. 기하 셰이더, 테셀레이션, 바인딩 배열(descriptor indexing), 여러 큐, 서브패스, f64에 해당하는 항목은 없다 | [문서] 명세 |
| gpuweb의 제안(새 기능과 한도) | 명세에 아직 없는 것은 쓸 수 없다. 8절의 빈칸 가운데 무엇이 제안에 올랐는지는 이슈를 열지 못해 모른다 | [문서] 명세의 목록, 이슈는 확인하지 못함 |
| WebNN | 신경망 그래프의 연산자만 돌리고, 명세가 사용자 정의 셰이더를 지원하지 않는다고 한다. CPU, GPU, NPU 가운데 장치는 브라우저가 고른다. 그래픽 경로가 되지 못한다 | [문서] |
| WebCodecs | 영상과 소리의 인코딩과 디코딩을 하드웨어 코덱으로 맡기는 길이다. 그리기와 계산을 받지 못한다. 동영상 코덱은 D5의 별개 경로에서 쓸 수 있다 | [추론] 명세를 열지 않음 |
| WebXR | 헤드셋에 그리는 길이고 그리기 자체는 WebGL이나 WebGPU로 한다 | [추론] 명세를 열지 않음 |
| Chrome의 Isolated Web Apps | 서명한 묶음, 엄격한 CSP, Direct Sockets와 Controlled Frame 같은 높은 신뢰의 API가 더해지지만 GPU에 관한 항목은 소개에 없다. 지금은 관리되는 ChromeOS에만 설치된다고 적혀 있다 | [문서] 소개 문서 |
| 확장의 네이티브 메시징 | 확장이 사용자가 따로 설치한 네이티브 프로그램을 stdio로 불러, 그 프로그램이 GPU를 쓴다. 웹 페이지의 길이 아니라 네이티브 호스트를 까는 길이다. Firefox와 Chrome에서 되고, Safari는 앱 번들 안의 확장 방식이라 다르다 | [문서] MDN, Safari는 [추론] |
| 로컬 도우미(루프백 WebSocket) | 위와 같다. 설치할 수 있는 사용자는 DSA의 네이티브 호스트를 설치하는 편이 낫다(9절의 판단) | [추론] |

**결론.** [추론] 웹 페이지가 GPU에 닿는 길은 WebGPU와 WebGL뿐이다. 다른 이름의 길(WebNN, WebCodecs, WebXR)은 특정한 일에 한정되고 일반 그리기를 받지 못한다. Isolated Web Apps는 GPU 길을 더하지 않는다. 브라우저를 벗어나는 길은 네이티브 프로그램을 따로 설치하는 것뿐이고, 그것은 브라우저 호스트가 아니다. 그래서 브라우저 호스트는 8절대로 WebGPU 위에서 가고, 빈칸은 호환 처리로 메운다(INTENT D40). 시간이 지나 WebGPU에 기능이 더해지면 8절의 표에서 호환 처리가 줄 뿐 구조는 바뀌지 않는다. 명세의 나머지 30만 자와 gpuweb 이슈는 읽지 않았다.

### 결정

소유자 결정(2026-12-21)은 INTENT D40에 적는다. 이 절은 그 결정이 서는지 확인한 것이다. 6.6의 순서와 7절의 대응은 제안이며, 첫 측정은 WebAssembly 호스트가 브라우저에서 선 뒤에 한다.

## R147. 화면에 없을 때의 iOS 앱 호스트, 그리고 Android 호스트에서 게스트 프로세스마다 호스트 프로세스 (2026-12-21)

**질문.** 소유자가 2026-12-21에 두 가지를 물었다. (1) iOS 앱 호스트(INTENT D40, R146)에서 앱이 화면에 없을 때 WebAssembly 쪽을 백그라운드 서비스처럼 계속 돌릴 수 있는가. (2) Android 호스트에서 게스트 프로세스마다 호스트 프로세스를 둘 수 있는가. Android 앱은 프로세스를 미리 선언해야 한다고 알고 있다.

**기준과 방법.** 2026-12-21. 기기에서 실행하지 않았고 코드를 쓰지 않았다. WebFetch로 연 1차 자료는 WebKit `Source/WebKit/UIProcess/ProcessThrottler.cpp`(main), AOSP `system/sepolicy` `private/untrusted_app_all.te`(main)다. Apple의 `BGContinuedProcessingTask` 문서 페이지는 본문이 열리지 않았다(JavaScript로 그리는 페이지). 그 밖은 알려진 문서의 내용을 적고, 이번에 다시 열지 못한 것은 [보도]나 [추론]으로 낮춰 적는다. 표시: [소스] 코드나 정책 파일, [문서] 공식 문서, [보도] 포럼과 2차 자료와 이번에 다시 열지 못한 문서, [추론] 이 문서의 판단.

### 1부. 화면에 없을 때의 iOS 앱 호스트

#### 1.1 WebContent 프로세스는 언제 멈추는가

- [소스] WebKit의 `ProcessThrottler`는 웹 프로세스마다 활동(activity)을 센다. 전경 활동이 있으면 `Foreground` 단언(assertion), 배경 활동만 있으면 `Background`(설정에 따라 `BackgroundIdleJetsam`), 아무 활동도 없으면 `Suspended`로 가고 그때 단언은 `NearSuspended`다. 활동이 다 끝나면 `PrepareToSuspend`를 보내고 `processSuspensionTimeout`(20초) 안에 준비가 끝나거나 시간이 다 되면 멈춘다.
- [추론] 즉 WebContent가 백그라운드에서 도는지는 UI 프로세스(우리 앱)가 그 웹 프로세스에 배경 활동을 걸어 주는지와, 앱 자신이 iOS에서 실행 시간을 받는지, 이 둘에 달렸다. 앱이 멈추면 WebKit은 웹 프로세스를 따라 멈춘다. 앱이 살아 있어도 WebKit이 배경 활동을 걸 이유(재생 중인 미디어 등)가 없으면 웹 프로세스는 멈춘다.
- [보도] WebKit은 웹 페이지가 소리를 재생하는 동안 그 프로세스에 미디어 재생용 배경 활동을 건다고 알려져 있다. 그래서 앱이 `audio` 백그라운드 모드를 가지고 웹 뷰 안에서 소리가 실제로 나는 동안에는 WebContent가 돈다는 보고가 있다. 앱이 네이티브 `AVAudioSession`으로 소리를 내는 경우, 앱 프로세스는 살지만 WebContent에 배경 활동이 걸린다는 기록은 찾지 못했다. 이 둘은 기기에서 확인해야 한다(1.6의 첫 실험).
- [문서] App Review 2.5.4는 백그라운드 모드를 그 목적(오디오 재생, VoIP, 위치 등)에만 쓰라고 한다. 소리를 내지 않으면서 무음을 재생해 앱을 깨워 두는 것은 이 규칙에 어긋나 거절 사유다.

결론: [추론] "소리가 실제로 나는 동안"만 Android가 계속 돈다. 음악 앱이 재생하는 동안 Android 전체가 돌 수는 있지만, 항상 켜 두는 수단은 아니다. 무음 재생은 쓰지 않는다.

#### 1.2 다른 백그라운드 수단

| 수단 | 주는 것 | WebContent가 도는가 |
| --- | --- | --- |
| `BGAppRefreshTask` | [문서] 시스템이 정한 때에 짧게(약 30초) 깨움 | [추론] 앱이 배경 활동을 걸면 그 동안만. 깨우는 때를 앱이 정하지 못한다 |
| `BGProcessingTask` | [문서] 충전 중, 기기가 쉴 때 몇 분. 시스템이 정한다 | [추론] 같음. 동기화 한 번에는 쓸 수 있으나 상시 실행은 아니다 |
| `BGContinuedProcessingTask`(iOS 26) | [보도] 사용자가 시작한 일(내보내기 등)을 진행 표시와 함께 백그라운드에서 이어 감. 사용자가 시스템 UI에서 취소할 수 있다 | [추론] "Android를 켜 두기"는 끝나는 일이 아니라 진행률이 없으므로 이 API의 목적에 맞지 않는다. 앱 설치나 백업 같은 개별 일에는 맞는다 |
| 위치(`location`) | [문서] 위치 갱신을 받는 동안 실행 | [추론] 게스트 앱이 위치를 실제로 쓸 때만 정당하다. 상시 수단으로 쓰면 2.5.4 위반 |
| VoIP와 PushKit | [문서] VoIP 푸시가 오면 앱을 깨우고 CallKit으로 통화를 바로 알려야 한다(iOS 13부터 강제) | [추론] 게스트의 통화 앱(전화, 메신저 통화)이 전화를 받을 때만 쓸 수 있다. 일반 깨우기로는 못 쓴다 |
| 무음 푸시(`content-available`) | [문서] 앱을 짧게(약 30초) 깨움. 시스템이 횟수를 조절하고 보장하지 않는다 | [추론] 그 30초 안에 WebContent에 배경 활동을 걸면 게스트가 메시지를 받아 처리할 수 있다. 다만 커널이 멈춰 있다가 깨어나는 것이라 1.4의 재개가 전제다 |

#### 1.3 Android 앱의 알림을 iOS에 넘기기

- [추론] iOS에서 상시 실행이 없으므로, 게스트 앱이 스스로 서버에 붙어 알림을 기다리는 모양은 화면에 없을 때 동작하지 않는다. 알림은 서버 쪽에서 APNs로 와야 한다.
- [문서] 이 프로젝트는 Google Play 서비스를 싣지 않는다(INTENT §2). 그래서 게스트 앱의 FCM은 기본으로 없다. 게스트의 푸시 길은 두 가지다.
  1. **UnifiedPush.** [보도] UnifiedPush는 앱이 "배포자(distributor)"에게 엔드포인트 URL을 받아 자기 서버에 알리고, 서버가 그 URL로 메시지를 보내는 열린 규약이다. 배포자를 DSA가 맡으면(게스트의 배포자 앱이 호스트에 엔드포인트를 묻는다) 엔드포인트는 DSA의 중계 서버를 가리키고, 중계는 APNs로 iOS 앱에 보낸다. iOS가 알림을 보이고, 사용자가 누르면 앱이 열리며 Android가 재개되어 메시지를 게스트 앱에 넘긴다.
  2. **사용자가 microG 등을 직접 넣은 경우.** FCM 메시지는 Google 서버에서 기기로 온다. 기기의 연결이 끊기면 받지 못하므로, iOS에서는 그 연결을 대신 쥔 중계가 필요하다. 이것은 사용자의 Google 계정 자격을 중계에 두는 일이라 프로젝트가 기본으로 하지 않는다 [추론].
- [추론] 알림을 iOS가 표시하려면 APNs 메시지 자체에 제목과 본문이 있거나, Notification Service Extension이 받은 뒤 고쳐 써야 한다. 확장은 WebContent를 띄울 수 없고 메모리가 작아서(수십 MB로 알려짐 [보도]) Android를 돌리지 못한다. 그래서 중계가 보내는 것은 "이 앱에 메시지가 왔다"와, UnifiedPush 메시지가 암호화되어 있으면(Web Push 암호화) 확장이 열 수 있는 일반 문구다. 실제 내용은 앱을 열어 Android가 처리한 뒤 게스트의 알림으로 다시 보인다.
- [추론] 중계 서버는 프로젝트가 운영하거나 사용자가 스스로 띄운다. APNs 키는 앱 개발자(배포자)의 것이므로, 다른 사람이 띄운 중계는 같은 앱으로 보낼 수 없다. 이것은 운영 결정이라 PROJECT에 묻는다.

#### 1.4 멈춤과 재개, 그리고 iOS가 죽였을 때

- [추론] 앱이 뒤로 가면 WebContent는 메모리를 쥔 채 멈춘다(1.1). 다시 앞으로 오면 그대로 이어서 돈다. 게스트 커널은 멈춘 동안 시간이 흐른 것을 시계(`performance.now()`, 벽시계)로 알아 타이머를 한꺼번에 처리한다. 이것은 Android 입장에서 기기가 깊은 잠에서 깬 것과 같다.
- [보도] iOS는 메모리가 부족하면 멈춘 프로세스부터 jetsam으로 끝낸다. 웹 프로세스가 끝나면 WKWebView는 `webViewWebContentProcessDidTerminate`를 부른다. 이때 Android는 전원이 꺼진 것과 같다.
- 스냅숏은 쓰지 않는다(INTENT D7, 소유자 결정). 그래서 다음 실행이 빠르려면 다시 부팅할 때 다시 하지 않아도 되는 것을 파일로 남긴다.
  - `/data`는 원래 영속이다. 앱의 데이터, 설치된 앱, 설정이 남는다.
  - 미리 번역한 wasm 모듈과 엔진이 컴파일한 결과(R146 6.2, 6.5)를 캐시로 남긴다. 부팅 시간의 큰 몫이 컴파일이므로 이것이 가장 큰 차이다 [추론].
  - ART의 부트 이미지와 앱의 AOT 결과(dex2oat 산출물)는 `/data/dalvik-cache`나 시스템 이미지에 있어 이미 남는다.
  - 열려 있던 태스크의 목록(어느 Android 앱의 어느 화면이었는지)을 호스트가 적어 두고, 재시작 뒤 그 앱을 다시 연다. 앱의 화면 상태는 Android의 `onSaveInstanceState`와 최근 작업 저장(`/data/system_ce/0/recent_tasks`)이 이미 맡는다.
- [추론] 깨끗하게 끝내는 순간이 없다는 점이 핵심이다. jetsam은 알림 없이 온다. 그래서 파일 시스템이 언제 끊겨도 깨지지 않아야 한다(ext4 저널, 쓰기 순서). 앱이 뒤로 갈 때(`sceneDidEnterBackground`) 커널에 `sync`를 한 번 시키는 것은 이벤트에 붙은 한 번의 비용이라 넣는다.

#### 1.5 1부의 답과 권장

- **WebAssembly 쪽만 백그라운드 서비스로 두는 길은 없다.** [추론] WebContent의 실행은 앱의 실행 시간과 WebKit의 배경 활동에 묶여 있고, 앱이 상시 실행을 받는 정당한 수단이 iOS에 없다. 소리, 위치, 통화처럼 실제로 쓰는 동안만 돈다.
- **권장.** (가) 화면에 없을 때 Android는 멈춘다고 정한다(D40의 "앱의 수명이 호스트의 수명"과 같은 말). (나) 게스트 앱이 소리를 재생하는 동안은 `audio` 모드로 계속 돈다. 소리는 웹 뷰 안에서(Web Audio) 내어 WebKit이 배경 활동을 걸게 한다. (다) 알림은 UnifiedPush 배포자와 APNs 중계로 받는다. 누르면 앱이 열리고 Android가 재개되어 메시지를 처리한다. 무음 푸시로 짧게 깨워 처리하는 것은 덤이다. (라) jetsam 뒤의 빠른 재시작은 `/data`, 컴파일된 모듈 캐시, 열린 태스크 목록으로 한다.
- **결정이 필요한 것.** APNs 중계를 누가 운영하는가(프로젝트, 사용자). PROJECT에 질문으로 남긴다.

#### 1.6 첫 실험(기기에서)

1. WKWebView 안에서 Web Audio로 소리를 내는 동안 앱을 뒤로 보내고 wasm 계산이 이어지는지 잰다. 네이티브 `AVAudioSession`만 쓸 때도 같이 잰다.
2. 무음 푸시로 깨운 30초 동안 WebContent가 다시 도는지 잰다.
3. 멈춘 WebContent가 몇 시간 뒤에도 남는지, 다른 큰 앱을 열면 언제 끝나는지 iPhone과 iPad에서 잰다.

### 2부. Android 호스트에서 게스트 프로세스마다 호스트 프로세스

#### 2.1 Linux 호스트가 지금 하는 것

[소스] `dsx/process/contain.linux.rs`, `guest.linux.rs`, `dsx/syscall/trap.linux.rs`, `pass.linux.rs`(upstream/develop, 2026-12-21).

- 커널 프로세스와 그것이 띄우는 모든 게스트 프로세스를 한 컨테이너에 넣는다. 컨테이너는 사용자 네임스페이스(권한 없이 사용자 자신), 마운트 네임스페이스(빈 루트에 필요한 것만), PID 네임스페이스, 네트워크 네임스페이스(추상 Unix 소켓을 호스트와 떼기)를 만들고, Landlock과 seccomp 허용 목록을 건다. 호스트 네트워크는 컨테이너의 첫 프로세스가 호스트 네트워크 네임스페이스에서 소켓을 만들어 건네는 방식이다.
- 게스트 프로세스는 호스트 프로세스 하나다. 정적으로 링크한 위치 무관 프로그램이 자기를 `[host]` 영역으로 옮기고, 그 밖의 주소를 모두 게스트에 내준다. 게스트 코드는 이 프로세스에서 게스트 주소 그대로 돈다.
- 모든 스레드에 seccomp 필터가 있다. 통과 목록에 있는 호출은 호스트 커널이 바로 하고, 나머지는 SIGSYS(`SECCOMP_RET_TRAP`)를 내어 스레드 자신의 시그널 처리기가 게스트 커널에 채널로 보낸다. `PR_SET_NO_NEW_PRIVS`를 먼저 켠다. 게스트가 자기 seccomp를 더하거나 디버거가 붙으면 좁히는 필터를 하나 더 건다.

#### 2.2 일반 앱(Play 설치, 루트 없음)이 Android 15/16/17에서 할 수 있는 것

| 항목 | 찾은 것 | 이 구조에 주는 뜻 |
| --- | --- | --- |
| `android:process`, `isolatedProcess` | [문서] 앱의 구성 요소(서비스, 액티비티)를 매니페스트에 적은 이름의 프로세스에서 띄운다. 프로세스는 Zygote에서 나온 Java 프로세스다. `isolatedProcess`는 따로 된 uid와 좁은 SELinux 도메인(`isolated_app`)을 준다. 선언은 정적이지만 이름 수의 상한은 문서에 없다 | 소유자가 아는 대로 미리 선언해야 한다. 다만 아래의 `fork`로 선언 없이 자식을 만들 수 있으므로 이것이 유일한 길은 아니다 |
| `fork`와 `exec` | [소스] `untrusted_app_all.te`는 앱 데이터 파일(`app_data_file`)에 `execute`(실행 가능 매핑)는 주지만 `execute_no_trans`(그 파일을 `execve`)는 주지 않는다. [문서] targetSdk 29부터 앱 홈 디렉터리의 파일을 `exec`하지 못한다(W^X). [보도] APK의 `nativeLibraryDir`(설치 때 풀린 `.so`)은 `exec`할 수 있어, Termux 등은 실행 파일을 `lib*.so` 이름으로 APK에 넣는다 | 게스트 프로세스의 호스트 프로그램(2.1의 정적 프로그램)을 APK의 `lib/` 안에 `libdsaguest.so`로 실어 `exec`하면 된다. `fork` 자체는 막혀 있지 않다 |
| 팬텀 프로세스 킬러 | [보도] Android 12부터 시스템은 앱이 `fork`한 프로세스(팬텀)를 세어 모든 앱 합계 32개를 넘으면 죽이고, CPU를 많이 쓰는 것도 죽인다. Android 12L/13에서는 `device_config`의 `max_phantom_processes`로, Android 14부터는 개발자 옵션 "자식 프로세스 제한 사용 중지"와 `settings put global settings_enable_monitor_phantom_procs false`로 끌 수 있다. 둘 다 adb나 개발자 옵션이 필요하다 | **결정적 제약.** Android의 게스트 프로세스는 부팅 직후에도 수십 개(init, 데몬, system_server, 앱들)다. 일반 사용자 기기에서는 32개를 넘으면 시스템이 죽인다 |
| cgroup | [추론] 앱은 자기 cgroup을 만들거나 옮기지 못한다(시스템이 uid와 pid로 관리) | 게스트 프로세스의 CPU와 메모리 몫은 게스트 커널의 스케줄러가 판단하고, 호스트 쪽 cgroup은 쓰지 않는다 |
| seccomp | [보도] `PR_SET_NO_NEW_PRIVS`와 `seccomp(SECCOMP_SET_MODE_FILTER)`는 앱이 자기 프로세스에 더할 수 있다(Zygote의 앱 필터 위에 쌓인다). `SECCOMP_RET_TRAP`과 SIGSYS 처리기는 앱에서 쓰인다(예: 일부 샌드박스 라이브러리). `SECCOMP_RET_USER_NOTIF`(`SECCOMP_FILTER_FLAG_NEW_LISTENER`)를 앱 도메인에서 쓴 기록은 찾지 못했다 | 2.1의 트랩(SIGSYS)은 그대로 선다 [추론]. 다만 Zygote의 앱 필터가 막는 호출은 호스트로 통과시킬 수 없고 늘 게스트 커널로 가야 한다(통과 목록을 Android 호스트에서 다시 잰다) |
| 사용자 네임스페이스 | [소스] `untrusted_app_all.te`에 `cap_userns`나 `user_namespace` 허용이 없다. [추론] SELinux가 앱의 `unshare(CLONE_NEWUSER)`를 막는다 | 마운트, PID, 네트워크 네임스페이스도 만들 수 없다. 2.1의 컨테이너는 Android 앱 안에서 서지 않는다 |
| Landlock | [보도] Android 커널 설정에 따라 다르고, 앱이 쓸 수 있는지 확인하지 못했다 | 기대하지 않는다 |
| `ptrace` | [소스] `allow untrusted_app_all self:process ptrace;`. 같은 도메인의 자기 프로세스에 붙을 수 있다 | 트랩의 대안이 되지만 느리다. 필요 없다 |
| `memfd_create` | [보도] 앱에서 쓸 수 있다(ashmem 대신 권장). 이번에 정책에서 확인하지 못했다 | 게스트 프로세스 사이와 커널과의 공유 페이지에 쓴다(D2의 memfd) |
| binderfs | [추론] 앱이 마운트할 수 없다. 게스트 binder는 게스트 커널이 맡으므로(D5, D1) 필요도 없다 | 영향 없음 |
| AVF/pKVM | [소스] R76: `MANAGE_VIRTUAL_MACHINE`은 `signature|preinstalled|development`, `USE_CUSTOM_VIRTUAL_MACHINE`은 `signature|development` | 일반 앱은 쓸 수 없다. 새 구조에는 VM도 없다(D1) |

#### 2.3 Termux와 비슷한 앱

- [보도] Termux는 셸과 그 자식들을 `fork`와 `exec`로 띄운다. 실행 파일을 targetSdk 28로 묶어 앱 데이터에서 `exec`하던 것을 Play 판에서는 못 하게 되어, `nativeLibraryDir` 방식으로 옮기는 작업이 있었다. Android 12 이후 팬텀 프로세스 킬러 때문에 "process completed (signal 9)"로 끝나는 보고가 많고, Termux 문서는 adb로 위 설정을 끄라고 안내한다.
- [보도] UserLAnd, AnLinux 등은 PRoot(`ptrace`로 시스템 콜을 바꾸는 사용자 공간 도구)로 Linux 배포판을 띄운다. 프로세스마다 호스트 프로세스이므로 같은 32개 제한을 받는다.
- [추론] 즉 "게스트 프로세스마다 호스트 프로세스"는 Android에서 기술적으로는 되지만, 시스템이 프로세스 수를 세어 죽이는 정책 때문에 일반 사용자 기기에서 기본 동작으로 둘 수 없다.

#### 2.4 Linux 호스트의 격리 중 Android 앱 안에서 서는 것과 서지 않는 것

| Linux 호스트의 것 | Android 앱 안에서 | 대신할 것 |
| --- | --- | --- |
| 프로세스마다 호스트 프로세스 | 기술적으로 됨, 32개 정책에 걸림 | 아래 2.5 |
| 정적 프로그램이 `[host]`로 옮기고 게스트 주소를 내줌 | 됨 [추론]. `nativeLibraryDir`에서 `exec`한 정적 프로그램은 같은 일을 한다. 단 Android의 `mmap_min_addr`, 앱 SELinux의 `execmem`(실행 가능 익명 메모리) 허용 여부를 확인해야 한다 | 게스트 코드를 실행 가능하게 매핑하는 것이 앱 도메인에서 허용되는지 첫 실험 |
| seccomp 필터와 SIGSYS 트랩 | 됨 [보도] | Zygote 필터와 겹치는 호출은 통과 목록에서 뺀다 |
| 사용자, 마운트, PID, 네트워크 네임스페이스 | 안 됨(SELinux) | 격리의 바깥 층은 Android의 앱 샌드박스(앱 uid, `untrusted_app` 도메인)가 맡는다. 이것이 Windows의 AppContainer 자리다. 파일은 앱의 데이터 디렉터리만 보이고, 네트워크는 앱의 `INTERNET` 권한대로다 |
| Landlock | 확인 못 함 | 필요 없다. 앱 샌드박스가 같은 일을 한다 |
| 호스트 네트워크 소켓을 첫 프로세스가 만들어 건넴 | 필요 없다 | 앱 프로세스가 곧 호스트 네트워크에 있다 |
| 게스트 프로세스와 커널 사이의 격리 | 지금은 서지 않는다. 트랩은 호스트의 쪽에서 낸 호출을 잡지 않고, 변경 큐도 앱이 쓸 수 있다(R161에서 바로잡음, 막는 길도 거기에 있다) | 같은 프로세스 모델이면(2.5의 나) 게스트 프로세스끼리는 주소 공간을 공유하므로 이 격리가 약해진다 |

#### 2.5 모델: 프로세스마다인가, 하나로 합치는가

- **(가) 프로세스마다 호스트 프로세스.** Linux 호스트와 같은 모양이고 격리가 가장 강하다. 팬텀 프로세스 킬러 때문에, 사용자가 adb나 개발자 옵션으로 제한을 끈 기기에서만 안정적이다 [추론].
- **(나) 모든 게스트 프로세스를 호스트 프로세스 하나(또는 몇 개)에.** iOS(R146 7절)와 같은 쪽이다. 게스트 프로세스마다 주소 공간이 따로 필요하므로, 한 호스트 프로세스에서는 게스트 주소를 겹쳐 둘 수 없다. 프로세스마다 다른 주소 범위에 두면 게스트의 고정 주소(`MAP_FIXED`, 실행 파일의 고정 위치)와 맞지 않는다. 이것은 R146의 wasm 경로처럼 번역기나 해석기가 주소를 바꾸는 모양이 되어 네이티브 실행의 이점을 잃는다 [추론].
- **(다) 선언한 프로세스 풀.** 매니페스트에 `android:process`로 서비스 N개를 선언해 두고, 게스트 프로세스마다 그 하나를 쓴다. 이 프로세스들은 시스템이 아는 앱 프로세스라 팬텀으로 세지 않는다 [보도: 팬텀은 앱이 직접 `fork`한 것만 센다]. 그러나 N은 매니페스트에 고정되고, 프로세스는 Zygote에서 ART와 함께 뜨므로 2.1의 "게스트 주소를 모두 내준다"를 할 수 없다(ART가 이미 주소를 쥐고 있다). 각 서비스 프로세스가 2.2의 정적 프로그램을 하나씩 `fork`하면 다시 팬텀이 된다. 다만 팬텀 수는 앱 프로세스마다 세는 것이 아니라 합계 32이므로 풀로 우회되지 않는다 [추론].

**권장.** [추론]
1. 기본은 (가)를 쓰되, 게스트 프로세스 수를 32개 아래에 묶는 것을 목표로 하지 않는다. Android는 부팅만으로도 그 수를 넘는다.
2. 그래서 Android 호스트는 두 모드를 갖는다. 팬텀 제한이 꺼진 기기(호스트 앱이 `settings_enable_monitor_phantom_procs`를 읽어 확인한다)에서는 (가). 꺼지지 않은 기기에서는 (나), 즉 iOS와 같은 한 프로세스 모양으로 내려간다. (나)의 실행기는 R146의 WebAssembly 경로를 그대로 쓰는 것이 가장 싸다(Android 호스트 앱이 WebView나 내장 wasm 엔진으로 같은 wasm 커널과 게스트를 돌린다). 그러면 core의 모양은 호스트마다 갈리지 않는다(D13, D40의 "순서가 설계를 바꾸지 않는다").
3. 첫 실험에서 Android 15/16/17 기기에 `nativeLibraryDir`의 정적 프로그램을 `exec`하고, 게스트 주소를 실행 가능하게 매핑하고, seccomp `RET_TRAP` 필터를 걸어 SIGSYS를 받는 것까지 잰다. 팬텀 제한을 켠 채 33개를 띄워 죽는 것도 확인한다.
4. 사용자에게 adb 설정을 요구하는 것을 기본 경로로 두는 것은 "앱이 기다리지 않고 열린다"와 쉬운 설치(INTENT의 목표)에 어긋난다. (가)를 기본으로 할지는 소유자가 정한다. PROJECT에 질문으로 남긴다.

### 남은 질문(소유자)

- iOS: APNs 중계를 프로젝트가 운영하는가.
- Android: 팬텀 제한이 켜진 기기에서 (나)로 내려가는 것을 받아들이는가, 아니면 (가)만 지원하고 설치 안내에서 제한을 끄게 하는가.

## R148. iOS 호스트에서 중계 서버 없이 알림을 받는 길 (2026-12-21)

**질문.** R147 1부는 게스트의 UnifiedPush 배포자가 DSA의 중계 서버를 가리키고 그 서버가 APNs로 보내는 길을 권했다. 소유자는 2026-12-21에 이를 물렸다: 중계 서버는 사용자마다(또는 프로젝트가 사용자마다) 운영해야 하므로 받아들이지 않는다. 앱이 화면에 없을 때(Android는 WKWebView의 WebContent 안에서 돌고, 앱이 화면을 떠난 몇 초 뒤 멈춘다) 사용자별, 프로젝트 운영 중계 없이 Android 앱의 알림이 사용자에게 닿는 다른 길을 찾는다.

**기준과 방법.** 2026-12-21. 기기에서 실행하지 않았고 코드를 쓰지 않았다. WebFetch로 연 자료는 아래와 같다. 근거의 종류를 표시한다: [문서] 공식 문서나 프로젝트 문서의 본문을 직접 읽음, [보도] 포럼, 블로그, 보도, 또는 열린 페이지가 제목뿐이라 도구가 일반 지식으로 채운 것(원문 확인이 남음), [추론] 위에서 이끈 것.

- 열려서 본문을 읽은 것: WebKit 블로그 "Web Push for Web Apps on iOS and iPadOS", Apple 개발자 포럼 스레드 760767, ntfy 문서(`config`, `privacy`, `terms`, `faq`), UnifiedPush의 `users/distributors`, `users/faq`, `developers/spec/definitions`, Firebase의 iOS 클라이언트 문서, Sygnal의 GitHub 저장소.
- 본문이 열리지 않은 것(제목만 받아 도구가 일반 지식으로 채움): Apple의 `wkwebview`, `scheduling-a-notification-locally-from-your-app`, `setting-up-a-remote-notification-server`, ActivityKit 푸시, Notification Service Extension, `BGAppRefreshTask`, AlarmKit, `sending-web-push-notifications-in-web-apps-and-browsers` 문서. 이들의 수치(대기 중 로컬 알림 64개, 약 30초, 확장의 메모리 한도 등)는 [보도]로 둔다. 기기 실험(6절)에서 확인한다.
- 열리지 않았거나 답이 없던 것: microG의 Cloud Messaging 설명(위키 첫 페이지에 없음), autopush-rs의 APNs 다리 여부(README에 없음), UnifiedPush 사양의 Web Push 암호화와 VAPID 쓰임(정의 페이지에 없음).

### 1. 왜 서버가 필요한가: APNs의 구조

- [문서] APNs로 보내는 쪽(provider)은 앱 개발자 팀의 인증 키(.p8)와 팀 ID로 서명하고, 대상은 앱의 번들 ID(topic)다. Sygnal의 설정(`keyfile`, `key_id`, `team_id`, `topic`)이 이 구조를 그대로 보여 준다.
- [보도] 다른 팀의 번들 ID로는 보낼 수 없고, 기기 토큰은 그 기기의 그 앱에만 발급된다.
- [추론] 그러므로 "DSA의 iOS 앱"에 APNs로 닿게 하는 모든 길에는 DSA 팀의 키를 쥔 서버가 어딘가에 있다. 그 서버가 Apple의 것이냐, Google의 것이냐, 프로젝트의 것이냐가 갈림이다. 사용자마다 또는 프로젝트가 사용자마다 운영하는 서버만 소유자가 거부했다. 그래서 키를 Apple이나 이미 있는 공용 서비스가 쥐는 길을 먼저 본다. Element(Sygnal), Signal, Home Assistant 같은 iOS 앱도 모두 자기 팀의 키를 쥔 서버를 운영한다 [추론].

### 2. 길별 조사

#### 2.1 Web Push: Apple이 키를 쥐고 있는 유일한 길

- [문서] WebKit 블로그: iOS와 iPadOS 16.4부터 "홈 화면에 추가한 웹 앱"이 Web Push를 쓸 수 있다. 허가 요청은 사용자의 직접 동작(버튼 누름)에 이어서만 가능하다. "Web Push는 모든 Apple 기기의 네이티브 푸시와 같은 APNs를 쓴다." Apple 개발자 프로그램 가입이 필요 없다. 서버는 `*.push.apple.com`을 허용해야 한다.
- [문서] Apple 개발자 포럼 스레드 760767: DTS 엔지니어의 채택된 답은 "Web Push 알림은 WKWebView가 있는 앱에서는 동작하지 않는다. 그 앱은 네이티브 푸시는 쓸 수 있다." Service Worker 자체는 WKWebView에서 동작한다고 한다. 이유는 답하지 않았다.
- [추론] 그러므로 D40의 네이티브 앱 안의 WKWebView(Android가 도는 곳)는 Web Push를 받을 수 없다. 사용자가 쓰는 앱이 네이티브 앱이라는 점은 바뀌지 않는다.
- [보도] Web Push의 엔드포인트는 Apple의 푸시 서비스(`web.push.apple.com`)에 있고, 서버는 VAPID 키로 서명한다. 즉 보내는 쪽 서버가 엔드포인트와 구독 키만 알면 보낼 수 있고, DSA 팀의 키가 필요 없다. 페이로드는 RFC 8291로 구독자의 키로 암호화되므로 Apple은 내용을 읽지 못한다 [추론]. `userVisibleOnly: true`라서 푸시마다 보이는 알림을 내야 한다 [보도].
- [추론] 따라서 **호스트의 옆에 "홈 화면 웹 앱"(PWA) 하나를 두는** 변형이 중계 서버 없이 되는 유일한 Apple 쪽 길이다.
  1. 정적 파일만 있는 PWA(Service Worker 포함)를 정적 호스팅(예: 저장소의 Pages)에 둔다. 상태도 계정도 없으므로 "운영하는 중계"가 아니다. 호스팅이 끊겨도 이미 설치된 PWA는 캐시로 돈다 [추론].
  2. 사용자가 PWA를 홈 화면에 추가하고 버튼을 눌러 구독한다. Apple이 엔드포인트와 키를 준다.
  3. 구독 정보(엔드포인트, `p256dh`, `auth`)를 네이티브 DSA 앱으로 넘긴다. 같은 기기의 다른 앱이라 저장소를 공유하지 않으므로 URL 스킴(`dsa://`)이나 클립보드로 넘기는 한 번의 사용자 동작이 필요하다 [추론].
  4. 게스트의 UnifiedPush 배포자(우리가 게스트에 두는 얇은 앱)가 앱에 그 엔드포인트를 돌려준다. 앱 서버가 Web Push 규약(RFC 8030, 8291, 8292)으로 보내는 경우 그대로 Apple에 간다. [문서] UnifiedPush의 정의에서 엔드포인트는 "Web Push(RFC 8030)에서 정의한 Push Resource의 URL"이다. 암호화와 VAPID를 UnifiedPush가 쓰는지는 열린 페이지에서 확인하지 못했다. 앱 서버가 UnifiedPush 전용 평문 POST만 지원하면 Apple 엔드포인트는 받지 않는다 [추론].
  5. PWA의 Service Worker가 푸시를 받으면 복호화된 페이로드로 알림을 띄운다. 알림 문구는 페이로드 안에 있어야 한다(Matrix처럼 앱 서버가 본문을 직접 싣는 경우). 이벤트 ID만 오는 형식이면 Service Worker가 앱 서버에서 내용을 가져와야 하는데, 자격 증명이 게스트 안에 있으므로 못 한다 [추론].
- 한계 [추론]: (가) 알림이 PWA의 이름과 아이콘으로 뜨고 Android 앱의 것으로 뜨지 않는다. 앱별 구분은 알림 제목에 넣는다. (나) 알림을 누르면 PWA가 열리고, DSA 네이티브 앱으로 가려면 한 번 더 누르는 동작이 필요할 수 있다(범용 링크로 넘기는 동작은 확인하지 못했다). (다) 홈 화면에 추가하는 설치 단계가 하나 더 든다. (라) 앱 서버가 Web Push 형식으로 보내야 한다. (마) Apple이 푸시 서비스에서 약속하는 전달 보장은 없다 [보도].

#### 2.2 이미 있는 공용 중계가 앱의 키 없이 쓰이는가

| 서비스 | 확인한 것 | 우리 앱에 쓸 수 있는가 |
| --- | --- | --- |
| ntfy.sh의 iOS 앱과 상위 서버 | [문서] iOS 앱이 있고, 자체 서버는 `upstream-base-url`(기본 `ntfy.sh`)로 "poll request"(메시지 ID와 주제 URL의 SHA256 해시, 본문은 "New message")를 상위 서버에 보내고, 상위 서버가 Firebase를 거쳐 APNs로 ntfy 앱을 깨운다. 앱이 깨어나 자체 서버에서 실제 메시지를 가져온다. "자기 iOS 앱을 빌드하면 자기 APNs/Firebase 연결을 가진 다른 상위 서버를 가리킬 수 있다." | 아니다. 상위 서버가 쥔 키는 ntfy 앱의 번들 ID용이다. DSA 앱의 번들 ID로는 못 보낸다 [추론]. 우리 앱에 쓰려면 우리 키를 쥔 상위 서버(= 프로젝트 운영 중계)가 필요하다 |
| ntfy 앱을 사용자가 따로 설치하고 쓰는 길 | [문서] ntfy iOS 앱은 자기 서버의 주제를 구독할 수 있다. ntfy.sh는 공용이다 | 가능하나 알림이 ntfy 앱의 것이다. 게스트의 UnifiedPush 배포자가 `ntfy.sh/<임의 주제>`를 엔드포인트로 주고 사용자가 ntfy 앱에서 그 주제를 구독하는 모양이다. 앱 서버가 보낸 UnifiedPush 본문이 ntfy 앱에서 읽을 수 있게 표시되는지는 확인하지 못했다(Android의 ntfy는 UnifiedPush 배포자로 복원하지만 iOS 앱은 그 역할이 없다 [추론]) |
| ntfy.sh의 약관과 개인정보 | [문서] 최선 노력이며 "어떤 가동 시간, 전달 시간, 전달 자체도 보장하지 않는다". 속도 제한을 우회하거나 "부당하거나 불균형하게 큰 부하"를 주면 안 된다. 서버 로그에 IP, 시각, 주제, 사용자 에이전트가 최대 60일 남는다. 메시지는 기본 12시간 캐시된다. iOS 앱은 Firebase와 Apple의 푸시 서비스를 거치고, 건별 전달에서는 제목과 본문이 Google의 FCM과 Apple을 지난다. 서버가 읽기 권한을 확인한 뒤 보낸다 | 모든 DSA 사용자의 알림을 ntfy.sh에 기본으로 몰면 "불균형한 부하"에 해당할 수 있다 [추론]. ntfy 운영자와 합의 없이 기본값으로 삼을 수 없다 |
| Mozilla autopush | [문서] README는 웹소켓 연결과 Megaphone 방송만 말한다. APNs 다리는 README에 없다. 저장소에 `apns_cert` 폴더가 있다 | 다리가 있더라도 쓰는 쪽(앱)의 인증서가 들어가는 구조라 [추론] 우리 앱에는 우리 인증서가 필요하다. 공용 인스턴스(`push.services.mozilla.com`)는 Firefox용이다 |
| UnifiedPush 공용 서버 | [문서] 배포자 목록은 Android와 Linux뿐이고 기본 푸시 서버는 Sunup, ntfy, gCompat-UP, KUnifiedPush다. UnifiedPush FAQ는 "iOS는 백그라운드 서비스를 지원하지 않으므로 지금은 iOS에서 동작하지 않는다"고 쓴다 | iOS 쪽 공용 배포가 없다 |
| Matrix Sygnal | [문서] 앱마다 자기 인증서나 `.p8` 키, `key_id`, `team_id`, `topic`을 설정에 둔다. 저장소는 보관됨(element-hq/sygnal로 이어짐) | 남의 키로 대신 보내는 구조가 아니다. Element가 자기 앱용으로 운영하는 것이다 |

[추론] 정리하면 "공용 중계가 우리 앱 번들 ID로 APNs를 대신 보내 주는" 서비스는 찾지 못했다. 그런 서비스가 있다면 그 운영자가 우리 키를 쥐게 되므로 이는 신뢰 문제를 남긴다.

#### 2.3 Google Play 서비스 없이 Android 앱이 푸시를 받는 방식

- [문서] UnifiedPush FAQ: LineageOS와 GrapheneOS 같은 구글 없는 Android는 대개 푸시 서비스가 없어서 사용자가 배포자 앱(ntfy, NextPush 등)을 설치한다. 앱은 배포자에게서 엔드포인트를 받는다.
- [보도] microG는 GmsCore 안에서 FCM(GCM) 수신을 대신한다. 이것은 기기가 Google의 푸시 서버에 연결을 계속 열어 두는 구조이므로, 기기가 멈추면 받지 못한다. 열린 페이지(microG 위키 첫 페이지)에서는 이 설명을 확인하지 못했다.
- [추론] 세 가지(FCM, UnifiedPush, 폴링) 모두 "게스트 안에서 연결이 살아 있음"을 전제로 한다. iOS 호스트에서 게스트는 화면에 없으면 멈추므로(R147 1.1) 이 연결 자체가 끊긴다. 연결을 쥐는 일은 Apple의 APNs 연결(기기 전체에 하나)이 대신해야 한다. 이것이 2.1, 2.2의 길이 필요한 이유다.

#### 2.4 FCM을 iOS 앱이 직접 쓰는 길

- [문서] Firebase iOS 클라이언트 문서: Firebase 프로젝트에 iOS 앱을 추가하고 **APNs 인증 키를 Firebase에 올려야** 한다. 앱이 `registerForRemoteNotifications`를 부르고 FCM이 식별자(FID)를 준다. 토큰은 앱 인스턴스마다 다르다.
- [추론] 게스트 앱의 FCM 토큰은 그 앱 개발자의 Firebase 프로젝트(발신자 ID, API 키)에서 발급된 것이다. 그 토큰으로 보내는 앱 서버는 그 프로젝트의 서버 키로 보낸다. iOS 앱이 같은 토큰을 얻으려면 그 앱 개발자의 Firebase 프로젝트에 우리 iOS 앱이 등록되어 있고 APNs 키가 올라가 있어야 하는데, 그것은 남의 프로젝트라 불가능하다. 반대로 DSA가 자기 Firebase 프로젝트를 만들어 iOS 앱을 등록하면 DSA의 FCM 토큰이 생기지만, 게스트 앱 서버는 그 토큰을 모르고 보낼 이유도 없다. 앱 서버가 DSA의 토큰으로 보내게 하려면 또 중계(토큰 변환)가 필요하다.
- [추론] "Google Play 서비스나 스토어를 프로젝트가 싣지 않는다"(AGENTS의 하드 제약, INTENT §2)는 Android 이미지에 대한 규칙이다. iOS 앱이 Firebase SDK를 쓰는 것은 Play 서비스를 싣는 것이 아니다. 다만 결론은 위와 같아서 이 길은 쓸모가 없고, 규칙 위반 여부는 쟁점이 되지 않는다. 사용자가 게스트에 microG를 직접 넣는 경우의 FCM도 같은 이유로 iOS로 이어지지 않는다.

#### 2.5 로컬 알림: Android의 알람을 iOS의 예약 알림으로

- [보도] `UNNotificationRequest`는 시간 트리거(`UNTimeIntervalNotificationTrigger`, `UNCalendarNotificationTrigger`)와 위치 트리거를 가지고, 앱이 실행 중이지 않아도 전달된다. 앱당 대기 중인 요청은 64개까지다.
- [보도] iOS 26의 AlarmKit은 무음과 집중 모드를 뚫는 알람을 예약한다. 앱은 사용 설명 문자열(`NSAlarmKitUsageDescription`)과 사용자 허가가 필요하다.
- [추론] 이것이 풀 수 있는 범위는 **알림 내용이 예약 시점에 정해지는 것**이다.
  - 맞는 것: 시계 앱의 알람과 타이머, 캘린더 일정과 미리 알림(우리가 이미지에 싣는 앱들이므로 예약 시점에 제목과 시각을 호스트에 넘기게 만들 수 있다), 반복 알람. `AlarmManager.setAlarmClock`(사용자에게 보이는 알람)은 예약 시점에 시각이 있고, 앱이 라벨을 붙인다.
  - 안 맞는 것: 일반 앱이 `AlarmManager.set*`로 `PendingIntent`를 예약하는 경우. 알림은 알람이 울릴 때 앱 코드가 만들므로, 예약 시점에는 내용을 모른다. iOS에는 "그 시각에 앱 코드를 실행"하는 수단이 없다. 예약 알림은 "알림이 있다"는 사실과 일반 문구를 보일 수 있을 뿐이고, 앱을 깨우는 것은 사용자가 누를 때다.
- [추론] 구현은 호스트가 게스트의 알람 예약을 이벤트로 받는 것이다. 게스트의 `AlarmManagerService`가 알람을 바꿀 때마다 호스트에 알려, 호스트가 `UNNotificationRequest`를 갱신한다(폴링이 아니다). 앱이 뒤로 갈 때 한 번 일괄로 동기하는 방법도 있으나, 앱이 멈춘 뒤 바뀌는 알람은 없으므로(게스트도 멈춘다) 앞의 이벤트 방식과 결과가 같다. 64개를 넘으면 가장 가까운 것부터 채우고, 앱이 앞으로 올 때 다시 채운다.

#### 2.6 BGAppRefreshTask: 폴링 앱

- [보도] `BGAppRefreshTask`는 시스템이 사용 패턴에 따라 정한 때에 약 30초 동안 앱을 깨운다. `earliestBeginDate`는 하한일 뿐이고, 시스템이 더 늦추거나 하지 않을 수 있다.
- [추론] 프로젝트가 폴링을 설계의 지름길로 쓰지 않는다는 규칙(AGENTS 8)에 비추어 구분한다.
  - 우리가 일정 간격 타이머로 서버를 두드리는 것은 폴링이고 쓰지 않는다.
  - OS가 깨우는 일을 **이벤트로 받아** 그때 게스트의 동기 이벤트(`ConnectivityManager` 갱신, `JobScheduler`의 대기 작업, `SyncAdapter`)를 한 번 일으키는 것은 OS의 이벤트다. 깨우는 시점과 횟수는 Apple이 정하고 우리는 간격을 정하지 않는다. 폴링하던 게스트 앱의 코드가 그 한 번에 서버를 확인한다.
  - 그러나 깨우는 간격은 보통 몇십 분에서 몇 시간이고 보장이 없으며, 사용자가 자주 쓰지 않는 앱은 더 드물어진다. 지연이 큰 동기(메일 가져오기, 피드 갱신)에만 쓰고 알림 전달 수단으로 광고하지 않는다.
  - 깨어난 30초 안에 WebContent가 실제로 돌고 게스트가 재개되는지는 기기에서 확인해야 한다(R147 1.6의 2번 실험과 같다).

#### 2.7 Live Activities와 Notification Service Extension

- [보도] Live Activities는 앱이 시작해 최대 8시간(마친 뒤 잠금 화면에 최대 4시간 더) 보이고, 갱신과 시작이 푸시(push-to-start 토큰, 활동별 토큰)로 오면 **APNs 서버가 필요**하다. 앱 안에서 시작하고 로컬에서 갱신하는 것은 서버 없이 되나, 앱이 멈추면 갱신하지 못한다 [추론]. 따라서 새 알림 전달 수단은 아니다. 타이머, 스톱워치, 진행 중인 길 안내처럼 시각만 흐르는 것(`Text(timerInterval:)`로 시스템이 그린다 [보도])을 앱이 멈춘 뒤에도 보이는 용도로만 쓴다.
- [보도] Notification Service Extension은 `mutable-content` 알림이 올 때 확장 프로세스(별도, 약 30초, 메모리 약 수십 MB)가 알림을 고쳐 쓴다. WebContent를 띄워 Android를 돌릴 수 없다. 확장이 해 줄 수 있는 것은 페이로드의 복호화(앱 그룹의 공유 키 사용)와 문구 가공이다. 즉 **알림을 보내는 쪽(푸시를 운반하는 서버)이 이미 있을 때** 문구를 읽히게 하는 도구이지, 푸시를 오게 하는 길이 아니다. 2.1의 PWA 쪽에서는 Service Worker가 같은 일을 한다.

### 3. 알림 종류별 조합

| 알림의 종류 | 서버 없이 닿는가 | 조합 |
| --- | --- | --- |
| 시계 알람, 타이머, 캘린더 일정, 미리 알림, 반복 알람(우리가 싣는 앱) | 닿는다 | 호스트가 게스트의 알람 변경을 이벤트로 받아 `UNNotificationRequest`(또는 iOS 26의 AlarmKit)로 예약(2.5). 64개 한도 안에서 가까운 것부터 |
| 일반 앱의 `AlarmManager` 예약 후 앱 코드가 만드는 알림 | 내용 없이만 닿는다 | 예약 알림으로 "앱이 할 일이 있다"만 알리고, 누르면 앱이 열려 그때 게스트가 처리한다. 앱이 열리는 순간까지 내용은 만들어지지 않는다 |
| 앱 서버가 Web Push 규약으로 보내는 메시지(UnifiedPush 사용 앱 중 Web Push를 지원하는 서버: 예를 들어 Matrix 계열, Fediverse 계열 [추론]) | 닿는다. 단 사용자가 PWA를 홈 화면에 추가해야 한다 | 2.1의 PWA + 게스트 UnifiedPush 배포자 |
| UnifiedPush를 쓰나 Web Push 규약이 아닌 평문 POST만 하는 앱 서버 | 닿지 않는다 | Apple 엔드포인트가 받지 않는다. ntfy 공용 서버를 엔드포인트로 두고 사용자가 ntfy 앱을 따로 쓰는 길(2.2)은 있으나 알림이 ntfy의 것이다 |
| FCM으로만 보내는 앱(대다수의 상용 앱) | 닿지 않는다 | 2.4. 토큰과 키가 앱 개발자의 Firebase에 묶여 있어 사용자 쪽에서 받을 길이 없다 |
| 폴링하는 앱(메일, 피드) | 지연이 큰 채로 닿는다 | `BGAppRefreshTask`가 깨우는 때(OS의 이벤트)에 한 번(2.6). 시간 보장 없음 |
| 통화(VoIP) | 이 조사에서는 다루지 않음 | R147 1.2의 PushKit은 서버가 PushKit 푸시를 보내야 한다. 서버 없이는 닿지 않는다 [추론] |
| 소리나 위치를 쓰는 동안의 알림 | 앱이 돌고 있으므로 닿는다 | R147 1.5의 `audio` 등. 알림 전달 수단이 아니라 게스트를 계속 돌리는 일이다 |

### 4. 불가능한 것

- [추론] **앱 서버가 FCM으로만 보내는 앱의 알림은, 앱이 화면에 없고 DSA가 APNs 키를 쥔 서버를 운영하지 않는 한 닿지 않는다.** FCM 토큰은 앱 개발자의 프로젝트에 묶여 있어 iOS 앱이 대신 받을 수 없다(2.4).
- [추론] **Web Push 규약이 아닌 UnifiedPush 앱 서버**와 **서버가 이벤트 ID만 보내는 형식**은 PWA 길에서 내용을 보이지 못한다.
- [추론] **알람이 울린 때에 앱 코드가 만드는 알림**(일반 앱의 `AlarmManager`)은 iOS에 앱 코드를 그 시각에 실행하는 수단이 없으므로 내용을 보이지 못한다.
- [추론] **Android 앱의 이름과 아이콘으로 뜨는 알림**은 PWA 길에서는 불가능하다. 네이티브 푸시(APNs)에서만 가능하다.
- [추론] 어떤 길도 "앱이 화면에 없는 동안 게스트에서 실행되는 코드"를 주지 못한다. 알림이 닿는 것과 앱이 그것을 처리하는 것은 별개이고, 후자는 사용자가 앱을 앞으로 가져온 때부터다(R147 1.1).

### 5. 권장

1. R147 1.3의 "DSA의 중계 서버가 APNs로 보낸다"는 기본 경로에서 뺀다. 서버를 운영하지 않는 것을 기본으로 한다.
2. 기본 조합: (가) 알람과 캘린더 류는 호스트의 로컬 알림 예약(AlarmKit 포함), (나) 서버가 보내는 알림은 PWA 기반 Web Push 길과 게스트의 UnifiedPush 배포자, (다) 폴링 앱은 `BGAppRefreshTask`가 주는 OS의 깨움에서 한 번, (라) 사용자가 쓰는 동안은 `audio` 등이 아니라 앱이 앞에 있다.
3. 설치 단계가 하나 늘어나는 것(PWA를 홈 화면에 추가)은 "앱이 기다리지 않고 열린다"와 쉬운 설치에 비용이다. 이 길을 필요로 하는 사용자만 고르게 해서 선택으로 둔다. 기본 경험(알람, 앱이 앞에 있을 때)은 그것 없이 완결된다.
4. FCM만 쓰는 앱의 알림이 닿지 않는 것은 한계로 사용자에게 말한다. 이것은 소유자가 정한 "프로젝트가 서버를 운영하지 않는다"의 직접 결과이고, 그 결정 아래에서는 Android 호스트와 같은 수준을 줄 수 없다. 이 차이를 숨기지 않는다.
5. 소유자가 서버 없는 원칙을 풀어 주면(프로젝트가 키를 쥔 중계), 3절의 "닿지 않는다"가 모두 닿게 된다. 그것은 R147 1.3의 원래 안이며, 소유자가 이미 거부했으므로 이 문서는 되살리지 않는다.

### 6. 첫 실험(기기에서)

1. iPhone에서 홈 화면에 추가한 PWA에 Web Push 구독을 만들어, 앱 서버 역할의 스크립트로 암호화된 페이로드를 보내 알림이 뜨는지와, 앱을 닫은 상태와 잠금 상태의 지연을 잰다.
2. 같은 구독을 UnifiedPush 앱 서버(Matrix의 Synapse, Mastodon)가 쓰는지 본다. 이 서버들이 Web Push 규약으로 엔드포인트에 보내는지, 평문으로 보내는지 확인한다.
3. PWA 알림을 누를 때 네이티브 DSA 앱으로 범용 링크가 넘어가는지 확인한다.
4. 시계 앱의 알람을 `UNNotificationRequest`와 AlarmKit으로 예약해, 앱을 강제 종료한 상태와 집중 모드에서 울리는지 잰다. 64개 한도에서 가장 가까운 것이 남는지 본다.
5. `BGAppRefreshTask`가 실제로 깨우는 간격과, 깨어난 시간 안에 WebContent가 도는지를 며칠 동안 잰다(R147 1.6의 2번과 함께).
6. Apple의 제목만 열린 문서들(2절 서두의 목록)의 수치를 원문으로 확인한다.

### 남은 질문(소유자)

- PWA 기반 Web Push 길을 선택 기능으로 넣는가. 설치 단계가 늘고 알림이 PWA의 이름으로 뜨는 한계가 있다.
- FCM만 쓰는 앱의 알림이 iOS에서 닿지 않는 것을 받아들이는가(서버 없는 원칙의 결과).
- ntfy 공용 서버를 기본 엔드포인트로 삼으려면 운영자와의 합의가 필요하다. 그 합의를 시도하는가, 아니면 PWA 길만 두는가.

## R149. LineageOS를 게스트 이미지의 기반으로 쓰는가 (2026-12-22)

Discord 사용자가 LineageOS 기반을 제안해서, Waydroid와 분리해 LineageOS 자체를 다시 판단했다. D18의 검토 대안은 "LineageOS(Waydroid 이미지)"를 한데 다뤘다. 방법은 LineageOS와 Waydroid 저장소의 소스와 커밋을 `gh api`로 읽고, LineageOS 블로그의 변경 기록을 대조한 것이다.

### 1. 확인한 것

| 항목 | 결과 | 출처 |
|---|---|---|
| 이미지를 만드는 방식 | DSA는 Google CI가 공개한 빌드 재료(`target_files`, `otatools`)를 빌드 번호와 SHA-256으로 고정해 받고, 고친 뒤 다시 서명한다. 소스에서 다시 빌드하는 것은 일부 프레임워크 모듈뿐이다. | D18, `subsystems/dsa/guest/image/inputs.json` |
| LineageOS의 공개 빌드 재료 | 가상 기기용 `target_files`를 공개하지 않는다. 바꾸면 OS 전체를 소스에서 빌드해야 하고, D18이 예비 경로로만 남긴 방식이 된다. | LineageOS 저장소, 위키 |
| 버전 지연 | Android 14~17 모두 AOSP 공개 뒤 약 넉 달 만에 나왔다(Android 17은 24.0, 2026-10-11). | LineageOS 블로그 Changelog 28~32 |
| 가상 기기 대상 | `virtio_x86_64`, `virtio_arm64`가 있으나 LineageOS 스스로 공식 지원이 아니라고 하고 공식 빌드가 없다. QEMU/libvirt용이다. | Changelog 29, 32, `android_device_virt_*` |
| 그래픽 | `drm_hwcomposer`, minigbm, Mesa(virgl, Intel)를 쓴다. 모두 AOSP와 freedesktop의 부품이고, 호스트 커널이 GPU를 직접 다루는 Linux DRM 호스트를 전제한다. DSA의 gfxstream 원격 렌더링과 맞지 않는다. | `virtio-common` `device-common.mk`, `BoardConfigCommon.mk` |
| 더해 주는 기능 | 런처(Trebuchet), SystemUI 옵션, LiveDisplay, 프로필, 제스처 등. D6로 런처와 SystemUI를 빼는 DSA에는 쓸 곳이 없다. 데스크톱 창, 비율, PC 기기 표시 기능은 없다. | `lineage-sdk` `LineageSettings.java` (lineage-24.0) |
| 제안된 기능 | 비율 고정 창(FR-57), PC 기기 선언(FR-17의 `pc`)은 DSA가 직접 구현했다. LineageOS에 재사용할 형태로 있는 것은 없다. | |
| 옮겨야 할 패치 | 버전마다 `frameworks/base` 31개, `frameworks/native` 9~10개, `hardware/interfaces`, keymint. | `subsystems/dsa/guest/framework/patches` |
| 이미 쓰는 곳 | 기본 앱(시계, 갤러리, 카메라, 음악, 녹음기 등)은 LineageOS 앱을 패치해 싣는다. | `apps/` |

### 2. Waydroid는 따로

Waydroid는 호스트와 Linux 커널을 함께 쓰는 LXC 컨테이너이고 Android 자신의 화면을 보여 주므로, 런처와 SystemUI가 갖춰진 완성 ROM이 필요해 LineageOS 이미지를 쓴다. DSA는 자기 커널을 쓰고 호스트가 셸이며 태스크마다 창을 띄우므로 이 이유가 해당하지 않는다(D21).

### 3. 결정

AOSP를 기반으로 유지한다. LineageOS로 바꾸면 소스 빌드, 넉 달의 지연, 패치 이전 비용이 생기고, 얻는 기능은 DSA가 걷어내는 셸 쪽이다. LineageOS는 지금처럼 기본 앱의 출처로 쓴다.

## R150. WebAssembly 호스트의 커널과 프로세스: 게스트 프로세스마다 Worker와 선형 메모리 (2026-12-23)

**질문.** 소유자의 틀(R146 7절과 10절)은 WebAssembly에 격리 칸의 자리만 준다. 게스트 프로세스마다 자기 Worker, 인스턴스, 선형 메모리가 있고 시스템 콜은 커널 인스턴스로 간다. 이 모양이 서는지, `arch/hosted`가 거기에 어떻게 대응하는지, 선형 메모리가 못 하는 일(COW, 일부 공유, 파일 매핑, 줄이기)을 무엇으로 대신하고 메모리를 얼마나 쓰는지, 앱 코드를 어떻게 돌리는 것이 나은지 묻는다. 그래픽은 다루지 않는다.

**기준과 방법.** 2026-12-23. 소스와 문서를 읽었고 아무것도 실행하지 않았다. 근거 표시는 R146과 같다: [문서], [소스], [보도], [추론]. 커널은 `android17-6.18-2026-12`(5bdf44a6fa30), 우리 코드는 `develop`의 06bc430ec다.

**읽은 것.**

- `dsx/kernel/linux/arch/hosted`, `dsx/kernel/host_table.calls`, `mm/own.c`, `mm/uaccess.c`.
- V8(d3b647099416)의 `src/objects/backing-store.cc`, `include/v8-internal.h`, `src/wasm/wasm-limits.h`, `src/flags/flag-definitions.h`. WebKit(3f420995eb1d)의 `runtime/OptionsList.h`, `runtime/BufferMemoryHandle.cpp`. Firefox의 `dom/workers/RuntimeService.cpp`.
- LLVM(5380df1b3527)의 scudo `allocator_config.h`, `size_class_map.h`, `primary64.h`.
- unkernel(https://github.com/pithings/unkernel, 2026-12-22 판)의 README와 문서, undroid.dev, elfconv(https://github.com/yomaytk/elfconv, 2026-10-01 판)의 README, webassembly.org의 기능 표.

### 1. 답

1. **소유자의 모양은 선다.** 다만 Chrome에서 게스트 프로세스가 약 124개를 넘을 수 없다. 부팅 직후가 93개라(R134) 앱에 남는 것은 약 31개다(3.1).
2. **선형 메모리에 게스트 주소를 그대로 놓을 수는 없다.** Android의 64비트 프로세스는 메모리 할당기 하나가 8.25 GiB의 주소를 예약한다. 그래서 프로세스마다 "게스트 주소에서 선형 메모리의 자리로" 가는 표가 있어야 한다(3.2). R146 7절에 없던 조건이다.
3. **시스템 콜은 스레드를 깨우지 않고 갈 수 있다.** 프로세스의 Worker가 커널 모듈의 인스턴스도 함께 갖고, 시스템 콜 때 그 Worker가 커널 코드를 직접 돈다(4절의 나). 메모리와 인스턴스의 분리는 그대로다.
4. **두 곳에서 복사가 한 번씩 있고, 그 뒤에는 한 벌이다.** 서로 나누게 된 개인 페이지를 공유 메모리로 옮기는 것과, 브라우저 저장소에서 읽는 것이다. 이 호스트의 사실이다(5절).
5. **사는 프로세스의 메모리도 돌려줄 수 있다.** 쓰는 페이지만 새 작은 메모리로 옮기고 옛 메모리를 버린다. 파일과 공유 페이지의 메모리도 같다. 남는 최고치는 커널 자신의 자료(슬랩, 페이지 기록과 표, 스택)뿐이다(5.4). 엔진이 옛 메모리를 언제 놓는지는 재야 한다.
6. **앱 코드를 돌리는 방식은 재고 나서 소유자가 정한다**(2026-12-23, 6절). 커널을 wasm으로 빌드해 부팅하는 일은 3~6절의 어느 답에도 걸리지 않으므로 먼저 한다.

### 2. 선례와 라이선스

| 프로젝트 | 증명한 것 | 이 설계와 다른 점 | 라이선스 |
| --- | --- | --- | --- |
| unkernel | 진짜 리눅스 7.3.8(MMU 코드 포함)이 탭에서 돈다. SMP 16개까지, 작업 전환은 JSPI. 커널이 `/init`까지 약 70 ms, `getppid` 약 170 ns [문서, 만든 이의 측정, Node] | 커널, 모든 프로세스, arm64 해석기와 JIT가 한 모듈과 한 선형 메모리에 있다. 소유자가 원하지 않는 모양이다 | 저장소 GPL-2.0. LLVM 패치 Apache-2.0(LLVM 예외), JS SDK MIT |
| undroid.dev | unkernel 위에서 LineageOS 20(Android 13)이 arm64 앱까지 돈다. 1~2 GiB, CPU 2개나 4개 [문서] | 위와 같다. 속도와 부팅 시간은 적혀 있지 않다 | 소스도 라이선스도 공개하지 않았다 |
| linux-wasm | 리눅스를 `clang`의 wasm 대상으로 빌드. Worker 여럿 [문서] | MMU 없는 커널. 프로그램도 wasm으로 다시 컴파일해야 한다 | 저장소 수준의 표시가 없다 |
| Twoyi Web | Android 13이 탭에서 돈다. 부팅 30초에서 1초 [보도, R76] | 리눅스 커널이 없다(R75). D1과 맞지 않는다 | 비공개 |
| elfconv | arm64 리눅스 ELF를 LLVM IR을 거쳐 wasm으로 미리 번역 [문서] | 정적 링크만 된다. 시스템 콜은 흉내 낸다 | Apache-2.0(Remill도 Apache-2.0) |

- 코드는 어디서도 가져오지 않는다. unkernel과 linux-wasm은 사실만 읽었다. 라이선스가 맞는 것은 elfconv와 Remill, 도구인 LLVM과 Binaryen(Apache-2.0)이다.
- **진짜 커널의 값.** [추론] Twoyi 방식보다 더 드는 것은 커널 시작 약 70 ms와, 시스템 콜마다 커널의 진입 일(seccomp, LSM, 감사)이다. Twoyi의 시스템 콜 수치는 공개되지 않아 견주지 못한다. Android의 부팅은 사용자 공간이 대부분이므로 두 부팅의 차이를 커널이 만든다고 볼 근거는 없다.

### 3. 소유자의 모양이 부딪히는 한계

#### 3.1 선형 메모리의 수

| 엔진 | 소스에 있는 것 | 뜻 |
| --- | --- | --- |
| V8, 데스크톱 | wasm32 메모리 하나가 최대 크기와 관계없이 주소 8 GiB를 예약한다(`kFullGuardSize32`). 샌드박스는 1 TiB이고 예약은 그 안에서만 한다. 실패하면 예외이며, 가드 없이 다시 하지 않는다 [소스] | 많아야 127개. 커널 하나, 공유 페이지 하나, 옮기는 동안의 새 메모리 하나(5.4)를 빼면 프로세스에 약 124개 [추론] |
| V8, Android와 ARM ChromeOS | 샌드박스 128 GiB [소스] | 15개 이하. 이 모양이 서지 않는다 [추론] |
| V8, Memory64 | 가드가 있으면 하나에 16 GiB를 예약한다 [소스] | wasm32보다 수가 절반이다. 그래서 wasm32를 쓴다 |
| WebKit | 가드 있는 메모리는 8개(작은 기기 3개). 넘으면 접근마다 경계를 검사하는 메모리가 된다 [소스] | 수는 넉넉하지만 대부분의 프로세스가 느린 쪽이다 |
| Firefox | Worker가 도메인마다 512개(`MAX_WORKERS_PER_DOMAIN`) [소스]. 메모리의 수는 확인하지 못했다 | 프로세스 수로는 충분하다 |

StackBlitz의 글은 Chrome 96에서 1 TiB 제한이 없어졌다고 적지만 [보도], 지금 소스에서는 샌드박스가 다시 같은 한계를 만든다. 실제 브라우저의 수는 재야 한다.

**앱에 남는 수.** 앱마다의 프로세스 수를 센 측정은 RESEARCH에 없다. 있는 것은 다음이다.

| 근거 | 프로세스 |
| --- | --- |
| 새 구조, 부팅 직후, 앱 창 없음(R134) | 93개 |
| v0.2.2, Google Play 설치, Play 스토어 창 하나와 캐시된 앱 하나 | 사용자 프로세스 98개. 그 가운데 HAL과 네이티브 서비스가 32개 |
| 앱이 없을 때 남아 있던 Google Play 서비스 | 6개 |

[추론] 남는 것은 약 31개다. 사용자가 Google Play를 넣으면 약 25개다. 보통 앱은 매니페스트가 따로 말하지 않으면 하나를 쓰고, WebView를 쓰는 앱은 렌더러가 더해져 둘, 브라우저 앱은 탭마다 늘어 여럿을 쓴다. 그러면 함께 살아 있을 수 있는 앱은 하나짜리로 25~31개, 둘짜리로 12~15개다. 브라우저 앱 하나가 이 여유의 상당 부분을 쓸 수 있다. HAL을 쓸 때만 띄우면(FR-44) 최대 32개 가운데 일부가 앱의 몫이 된다. 앱마다의 수는 새 구조의 Windows 호스트에서 잴 수 있고, 이 호스트를 기다리지 않아도 된다.

- 프로세스를 줄이는 일(NFR-1, 쓸 때만 뜨는 HAL)이 여기서는 메모리뿐 아니라 되고 안 되고의 문제가 된다.
- 한계에 닿으면 커널이 새 주소 공간을 거절한다(`space_open`이 0). 게스트는 `fork` 실패를 받고 lmkd가 캐시된 앱을 끝낸다. 한 메모리에 프로세스 여럿을 넣는 우회는 격리를 약하게 하므로 넣지 않는다.

#### 3.2 게스트 주소는 4 GiB에 들어가지 않는다

- scudo의 `AndroidConfig`는 크기 종류마다 2^28바이트를 잡고, 종류는 33개(32개와 묶음용 하나)다 [소스]. 시작할 때 8.25 GiB를 한 번에 예약한다.
- ART는 `userfaultfd`가 없으면 이미지의 코드를 버리고 다시 컴파일한다(R134: 첫 부팅 144초와 87초). 그러므로 "아직 없는 페이지"를 만졌을 때 멈추는 일이 필요하다. wasm에는 그런 페이지가 없다.

| 길 | 되는 것 | 비용 |
| --- | --- | --- |
| (가) 주소를 그대로 쓰고 이미지를 4 GiB에 맞게 고친다 | 표가 필요 없고 접근이 가장 빠르다 | `mprotect`, 가드 페이지, `userfaultfd`, COW가 없다. 큰 주소를 예약하는 앱은 실패한다. 앱을 고치지 않는다는 D1과 어긋난다 |
| (나) 접근마다 표를 본다 | 커널의 페이지 표가 정한 권한이 모두 지켜진다. 자리는 쓴 페이지만큼만 든다 | 접근마다 주소 비교와 표 읽기 |
| (다) (나)에 번역기의 최적화를 더한다. 한 함수 안에서 같은 페이지로 확인된 접근(스택, 이어진 필드)은 검사를 한 번만 한다 | (나)와 같다 | 확인한 자리를 시스템 콜, 원자 연산의 동기화, 시그널 확인 지점에서 버려야 한다. 번역기가 복잡해진다 |

**권고: (나)로 시작하고 (다)는 재고 나서.** 표는 새로 만들지 않는다. 커널의 페이지 표가 원본이고, 프로세스의 인스턴스는 최근에 쓴 것만 작은 표(번역 표의 자리, CPU의 TLB에 해당)에 둔다. 커널이 `space_unmap`과 `space_settle`로 지우게 한다. 접근의 비용은 재지 않았다.

### 4. 시스템 콜: 누가 커널 코드를 도는가

| 모양 | 시스템 콜 하나 | 메모리 | 소유자의 틀 |
| --- | --- | --- | --- |
| (가) 커널은 자기 Worker에만 있다. 프로세스의 Worker가 요청을 쓰고 깨운 뒤 기다린다 | 깨우기 두 번. 공개된 측정을 찾지 못했다. Windows에서 같은 일이 4.5 µs다(R103) | 커널 인스턴스는 CPU 수만큼 | 맞는다. R146 7절의 모양이다 |
| (나) 프로세스의 Worker마다 커널 모듈의 인스턴스도 하나 있다. 시스템 콜 때 그 Worker가 커널 메모리 위에서 커널 코드를 돈다 | 함수 호출 하나. 깨우지 않는다. unkernel의 약 170 ns가 비교 대상이다 [추론] | Worker마다 커널 인스턴스의 전역과 함수 표. 컴파일된 코드는 한 브라우저 프로세스 안에서 나눈다(V8). 함수 표는 Worker 사이에 나눌 수 없어 수만 칸이 Worker마다 든다 [추론] | 맞는다. Worker, 인스턴스, 메모리가 프로세스마다 있고 시스템 콜은 커널 인스턴스로 간다 |
| (다) 커널 CPU의 Worker가 프로세스들의 인스턴스를 갖는다 | 함수 호출 하나 | 가장 적다. Worker가 CPU 수만큼이다 | 메모리와 인스턴스는 나뉘지만 자기 Worker가 없다 |

**권고: (나).**

- **CPU는 자격이다.** 커널의 CPU 수는 `navigator.hardwareConcurrency`를 따르고, Worker는 CPU 하나를 가진 동안에만 커널이나 게스트 코드를 돈다. 다른 프로세스로 넘어갈 때만 그 Worker를 `Atomics.notify`로 깨우고 자기는 `Atomics.wait`로 선다. 시스템 콜에는 깨우기가 없고, binder 왕복에는 두 번 있다.
- **작업이 CPU를 옮길 수 있다.** JSPI의 스택은 만든 Worker를 떠날 수 없다. (다)와 unkernel에서는 그래서 작업이 CPU에 묶인다. (나)에서는 CPU 번호가 Worker 사이를 옮겨 다니므로 묶이지 않는다. 커널 스레드만 자기 CPU의 Worker에 묶인다.
- **스레드.** 게스트 스레드 하나가 그 프로세스의 Worker에 있는 JSPI 스택 하나다. 스레드마다 Worker를 두면 지난 측정의 사용자 스레드 수(846~1117개)만큼 Worker가 필요해 서지 않는다. 그 대신 한 프로세스의 스레드들은 Worker 하나에서 동시에 돌지 못한다. 렌더 스레드와 UI 스레드를 함께 돌리려면 그 프로세스의 둘째 Worker가 필요하고, 스레드는 만들 때 Worker가 정해진다. 언제 늘릴지는 재고 정한다.
- **시스템 콜에서 게스트의 wasm 스택이 비어 있어야 한다.** `hosted_guest()`는 지금도 `guest_run`이 돌아온 뒤에 시스템 콜과 시그널과 정지를 처리한다. 이 모양을 지키면 자는 스레드의 JSPI 스택에는 커널의 함수만 있고, 게스트의 상태는 `pt_regs`에 모두 있다. `fork`의 자식, 시그널, 5.4의 옮기기가 모두 여기에 기댄다. 해석기는 저절로 그렇다. 번역기는 게스트의 호출을 wasm의 호출로 겹치지 않고 꼬리 호출로 이어야 한다(꼬리 호출은 세 엔진에 있다). 그러면 게스트의 `ret`마다 주소로 함수를 찾는 값이 든다. 6절의 속도에 이 값이 들어간다.
- **iOS에서 커널이 네이티브이면** (나)는 쓸 수 없고 (가)가 된다. 호스트 표(`guest_run`, `space_map`)가 두 모양의 경계이므로 `arch/hosted`의 정책 코드는 같다.
- (나)의 Worker당 메모리는 재지 않았다. 93개이면 Worker 하나에 1 MiB만 더해도 93 MiB라, NFR-1의 100 MiB를 거의 다 쓴다. **첫 측정이 이것이고, 크면 (다)를 소유자에게 다시 묻는다.**

### 5. 메모리: 선형 메모리가 못 하는 네 가지

우리 커널에는 이미 개인 페이지를 그 프로세스의 메모리에 두는 장치가 있다(`page_owners`, `mm/own.c`). 이 호스트에서는 "그 프로세스의 메모리"가 그 프로세스의 선형 메모리다. 둘 이상이 나누는 페이지와 파일의 페이지는 **공유 메모리** 하나에 둔다. 커널의 C 코드가 있는 커널 메모리와 다른 메모리다. 커널 메모리에는 커널이 주소로 직접 만지는 것만 있다. 이렇게 셋으로 나누는 까닭은 5.4에 있다.

#### 5.1 일부만 나누기 (binder, memfd, 라이브러리, 부트 이미지)

| 길 | 메모리 | 비용과 위험 |
| --- | --- | --- |
| 나누는 페이지마다 프로세스에 한 벌씩 복사 | 나누는 수만큼 곱해진다. 파일 캐시 122 MiB가 프로세스마다 생길 수 있다 | 쓰기가 서로 보이지 않아 `MAP_SHARED`가 깨진다. 버린다 |
| 공유 메모리를 둘째 메모리로 붙인다(multi-memory). 표의 한 비트가 어느 메모리인지 말한다 | 한 벌 | 번역된 코드 전체가 남의 공유 페이지에 닿을 수 있어, 격리가 번역기의 검사에 달린다. 커널 메모리에는 닿지 않는다. Safari에는 multi-memory가 없다 [문서]. R146 6.3의 "있음"은 틀렸다 |
| 작은 고정 모듈의 함수로만 읽고 쓴다. 프로세스의 인스턴스는 공유 메모리를 받지 않고 그 함수들만 받는다 | 한 벌 | 접근마다 인스턴스 사이의 호출. 믿을 코드가 함수 십여 개로 준다. 세 엔진에서 모두 된다 |

**권고: 셋째를 기준으로 하고, multi-memory는 속도를 재서 차이가 클 때 소유자에게 묻는다.** 격리를 주고 속도를 얻는 선택이기 때문이다. 부트 이미지와 `.dex`를 읽는 일이 모두 나누는 페이지라 차이가 작지 않을 수 있다.

#### 5.2 `fork`와 COW

| 길 | 메모리 | 비용 |
| --- | --- | --- |
| 선형 메모리를 통째로 복사 | 앱마다 zygote의 개인 페이지 전부 | `fork`마다 수십 MiB 복사 |
| 커널의 COW를 그대로 쓴다. `fork` 때 부모의 개인 페이지를 공유 메모리로 옮겨 둘이 읽기 전용으로 나누고, 쓰는 쪽이 자기 메모리에 새 페이지를 받는다 | 쓴 페이지만 늘어난다. 리눅스와 같다 | 옮기는 복사가 페이지마다 한 번. zygote는 첫 `fork`에서만 낸다. 옮긴 페이지는 5.1의 느린 접근이 된다. 부모 메모리의 빈자리는 부모가 다시 쓴다 |

**권고: 둘째.** `mm/own.c`가 이미 하는 일이라 COW 코드는 진짜 커널의 것이 그대로 선다. 페이지마다 복사가 한 번 있고, 두 벌로 남지는 않는다. wasm 스택은 복사할 수 없으므로 자식은 저장된 게스트 레지스터에서 시작한다(4절의 조건).

#### 5.3 파일

| 길 | 메모리 | 비용 |
| --- | --- | --- |
| 매핑한 프로세스마다 읽어 넣기 | 프로세스 수만큼 | 버린다 |
| 공유 메모리의 한 벌에 읽고 모두 그것을 쓴다 | 탭 안에서 한 벌. OPFS를 읽을 때 호스트 OS의 파일 캐시에 또 한 벌이 생길 수 있으나 OS가 거두는 메모리다 | 저장소에서 읽는 복사 한 번 |

**권고: 둘째.** 브라우저는 파일을 메모리에 붙이는 API를 주지 않으므로, D11의 "캐시 하나"는 이 호스트에서 "탭 안에 한 벌"이 된다. 시스템 이미지에는 지금도 DAX 경로가 있어(`fs/disk.c`, `file_show`) 커널의 페이지 캐시를 거치지 않는다. `file_show`가 파일의 조각을 공유 메모리에 읽어 넣는 것으로 바뀐다. 커널이 그 바이트를 읽는 곳(`read()`, 파일 시스템의 표)은 호스트의 복사 함수를 거쳐야 하고, 그 길은 새로 쓴다. 미리 번역한 코드는 모듈로 있으므로 `.so`의 코드 부분은 캐시에 거의 올라오지 않는다 [추론].

#### 5.4 돌려주기

SPEC NFR-1의 표는 이 호스트를 "wasm 메모리는 줄일 수 없어 한 번 커진 만큼 남는다. 따로 설계한다"로 남겨 두었다. 이 절이 그 설계다. 메모리 하나를 줄일 수는 없지만, 쓰는 것만 새 메모리로 옮기고 옛것을 버릴 수는 있다. 되는지는 "그 메모리의 주소를 직접 쥔 것이 있는가"로 갈린다.

| 메모리 | 주소를 직접 쥔 것 | 옮기고 버리기 |
| --- | --- | --- |
| 프로세스의 메모리 | 없다. 게스트 주소는 3.2의 표로만 자리가 된다 | 된다 |
| 공유 메모리(파일, `memfd`, `fork` 뒤의 페이지) | 없다. 5.1의 접근 함수와 표로만 닿는다 | 된다. 접근 함수 안에서는 잠들지 않으므로 프로세스보다 쉽다. 파일의 페이지는 옮기지 않고 버렸다가 다시 읽을 수도 있다 |
| 커널 메모리 | 있다. C의 포인터, 커널 스택, 자는 작업의 JSPI 스택에 있는 지역 변수 | 안 된다 |

**프로세스의 메모리를 옮기는 순서.**

1. 커널이 그 프로세스의 스레드를 모두 세운다. 진짜 커널에 이미 있는 cgroup 정지(freezer)와 같은 길이다. 자던 시스템 콜은 깨어나 `guest_signals()`까지 나오고, 풀리면 다시 시작한다. 깨울 수 없는 잠에 든 스레드가 있으면 그만둔다.
2. 새 `WebAssembly.Memory`를 쓰는 만큼의 크기로 만들고 쓰는 페이지만 복사한다.
3. 이미 컴파일된 모듈로 새 인스턴스를 만든다. 다시 컴파일하지 않는다.
4. 표와 `page_owners`의 자리를 새것으로 바꾸고 옛 인스턴스와 메모리를 놓는다.

**걸림돌을 하나씩 본 것** [추론, 표시한 것 말고].

| 물음 | 답 |
| --- | --- |
| 자는 JSPI 스택이 옛 인스턴스를 쥐지 않나 | 4절의 조건을 지키면 쥐지 않는다. 자는 스택에는 커널 인스턴스의 함수만 있다. 게스트의 호출을 wasm 호출로 겹치는 번역기라면 옮길 수 없다. 그래서 이 조건은 번역 방식의 조건이기도 하다 |
| 해석기 | 상태가 `pt_regs`와 표에 있으므로 메모리만 바꿔 준다 |
| 브라우저가 언제 놓나 | 마지막 참조가 GC로 사라질 때다. 페이지가 GC를 시킬 수는 없다. V8은 새 메모리의 예약이 실패하면 그 Worker에서만 GC를 하고 다시 한다 [소스]. `Atomics.wait`로 선 Worker는 이벤트 루프로 돌아가지 않아 GC할 때가 오지 않을 수 있다. 그래서 놓을 것이 있는 Worker는 `Atomics.waitAsync`로 기다려야 하고, 정말 놓는지와 얼마나 걸리는지를 재야 한다 |
| 누가 참조를 쥐나 | 그 프로세스의 Worker만 쥔다. 남의 프로세스의 메모리는 그 Worker에게 시켜 읽는다. `mm/own.c`가 지금 그렇게 한다. 프로세스가 끝나면 `Worker.terminate()`가 GC를 기다리지 않고 놓는 길이 된다 |
| 주소 8 GiB | 옮기는 동안 하나가 더 든다. 한 번에 한 프로세스만 옮긴다. GC가 늦으면 그동안 자리도 묶이므로, 옛것이 놓이기 전에는 다음 프로세스를 옮기지 않는다. 놓인 것은 `FinalizationRegistry`가 알린다 |
| 잠시 두 벌 | 쓰는 페이지만큼이 옮기는 동안 두 번 있다. 옛 메모리의 빈자리까지 합치면 GC 전의 최고치는 "옛것 전부와 쓰는 만큼"이다. 압박이 클수록 이 여유가 없으므로, 압박이 오기 전에 옮기는 것이 낫다 |
| 시간 | 복사를 초당 5 GiB로 보면 100 MiB에 약 20 ms다. 그동안 그 프로세스는 멈춘다. 보이는 앱에는 프레임 하나가 넘는다 |

**언제 옮기나.** 모두 일어난 일이고, 타이머도 되풀이해 묻기도 없다.

| 일 | 한다 |
| --- | --- |
| Android가 캐시된 앱을 얼린다(freezer) | 스레드가 이미 서 있다. 가장 좋은 때다 |
| 앱이 화면에서 사라져 `TRIM_MEMORY`를 받고 메모리를 놓는다 | 커널이 `page_drop`으로 놓은 페이지를 셀 때, 빈 것이 쓰는 것보다 많아지면 그 자리에서 정한다. 창이 보이는 앱은 하지 않고 표시만 해 두었다가 창이 사라질 때 한다 |
| 어느 메모리든 `memory.grow`가 필요하다 | 그 전에 공유 메모리의 깨끗한 파일 페이지를 거두고, 빈 것이 가장 많은 보이지 않는 프로세스를 옮긴다 |

브라우저는 웹 페이지에 메모리 압박을 알리는 이벤트를 주지 않으므로, 압박을 알려면 우리의 `memory.grow`밖에 없다. "빈 것이 쓰는 것보다 많으면"은 옮기는 복사보다 돌려받는 것이 큰 때라는 뜻이고, 값은 재고 고친다.

**남는 것: 커널 메모리.** 이것만 최고치가 탭을 닫을 때까지 남는다. 본 길은 이렇다.

| 길 | 되나 |
| --- | --- |
| 옮기고 버리기 | 안 된다. C의 포인터를 고칠 수 없다. JSPI 스택의 지역 변수는 읽을 수도 없다 |
| 커널의 페이지 옮기기(compaction)로 끝을 비우기 | 끝이 비어도 메모리를 줄일 수 없다 |
| `memory.discard` | 제안 단계이고 어느 브라우저에도 없다 [문서]. 나오면 이 한계가 없어진다 |
| 커널을 다시 시작하기 | 도는 프로그램을 모두 잃는다. 버린다 |
| 커널 메모리에 들어가는 것을 줄이기 | 된다. 파일, 공유 페이지, 개인 페이지가 모두 나가고 커널 자신의 자료만 남는다 |

그래서 마지막 길을 쓴다. 남는 것의 크기는 Windows에서 잰 값으로 어림한다. 커널 프로세스의 개인 메모리가 부팅 뒤 69~70 MiB였고, 거기에는 `struct page`, 슬랩, 페이지 표, 커널 스택이 들어 있다. `struct page`는 페이지마다 64바이트이고 시작할 때 채워지므로 게스트에 보이는 메모리 1 GiB마다 16 MiB다. 2 GiB로 시작하면 32 MiB다. 이 몫은 최고치가 아니라 정해진 값이다.

**정리.** unkernel의 모양에서는 모든 프로세스와 파일의 최고치가 한 메모리에 남는다. 이 설계에서는 앱을 닫거나 앱이 얼면 그 메모리가 돌아가고, 남는 것은 커널 자신의 자료뿐이다. 남은 위험은 하나다. 엔진이 놓아 준 메모리를 늦게 돌려주면 이 설계의 이득이 그만큼 준다. 그래서 8절의 측정에서 가장 먼저 확인한다.

#### 5.5 4 GiB와 Memory64

- 프로세스마다 4 GiB, 공유 메모리와 커널 메모리에 따로 4 GiB씩이다. 다만 지금의 `page_owners`는 다른 곳에 있는 페이지에도 커널의 물리 주소 하나를 쓰므로, 커널이 wasm32이면 게스트 전체의 페이지 합이 4 GiB를 넘지 못한다. 안 쓴 자리는 RAM을 쓰지 않는다.
- Memory64는 JS API가 메모리 하나에 16 GiB까지 준다 [소스]. Chrome 133, Firefox 134, Safari 27.3에 있다 [문서]. R76과 R146의 "Safari에 없음"은 이제 맞지 않는다. 커널만 Memory64로 바꾸면 합의 한계가 16 GiB가 되고, 커널의 접근에 경계 검사가 붙을 수 있다.
- **권고:** 커널의 C 코드는 `wasm64`(포인터 64비트)로 컴파일하고 Binaryen의 `--memory64-lowering`으로 wasm32 메모리에 맞춘다. arm64의 구조체 모양과 `arch/hosted`의 64비트 가정이 그대로 서고, 나중에 Memory64로 바꿀 때는 이 단계만 뺀다. unkernel이 같은 방법으로 도는 것이 선례다.

### 6. 앱 코드를 어떻게 돌리나 (재고 나서 정한다)

R146 6절의 순서는 제안이고 INTENT와 SPEC에 결정이 없다. 소유자는 아래의 측정을 본 뒤에 정한다고 했다(2026-12-23). 그 전에는 Android의 코드를 돌리는 번역기도 해석기도 제품에 넣지 않는다. 이 절은 공개된 근거를 견준 것이다.

| 방식 | 속도의 근거 | 메모리와 저장소 | 못 하는 것 |
| --- | --- | --- | --- |
| 해석 | unkernel: 초당 2억 5천만~3억 명령 [문서]. 요즘 CPU가 초당 약 100억 명령이므로 30~40배 느리다 [추론] | 가장 적다. 코드 캐시가 없다 | 없다. 어떤 코드도 돈다 |
| 실행 중 번역 | unkernel: 자기 해석기의 1.6~2.3배 [문서]. 네이티브의 15~25배 느림에 해당한다 [추론] | 만든 모듈과 엔진이 만든 기계어. unkernel은 CPU마다 약 9~24 MiB다 [문서]. (나)에서는 프로세스마다 생기고 나누지 못한다 | 처음 도는 코드는 해석한다. 앱 시작이 느리다 |
| 설치 때 번역 | 빌드 때와 같은 코드 | 앱의 모듈이 저장소에 하나. 번역하는 동안 탭의 CPU와 메모리를 쓴다 | 실행 중에 생기는 코드 |
| 빌드 때 번역 | elfconv: 소스에서 바로 만든 wasm의 78~96%(브라우저), 56~96%(WASI) [문서]. 에뮬레이터(container2wasm, v86)보다 30~70배 빠르다고 적는다 [문서, 시험 이름 없음]. wasm 자체는 네이티브보다 1.45~1.55배 느리다(R146). 곱하면 네이티브의 1.6~2.8배 [추론] | 모듈을 모든 프로세스가 나눈다. 내려받는 크기가 는다. elfconv는 크기를 적지 않았다. 추측 없이 모든 바이트를 코드로 보는 번역기(Elevator, arXiv 2605.08419, x86-64에서 arm64)는 코드가 47~62배가 된다 [문서] | 위와 같다 |

- 표의 elfconv 값에는 3.2의 접근 검사가 없다. 우리 값은 이보다 느리다. 얼마나인지는 재야 한다.
- **미리 번역이 어려운 곳.** elfconv는 공유 라이브러리를 아직 못 한다 [문서]. Android의 `.so`는 거의 모두 공유 라이브러리다. 간접 분기의 표는 실행 중 주소가 정해지므로 모듈과 게스트 주소를 파일의 자리(inode와 오프셋)로 이어야 하고, 그 페이지에 쓴 적이 있으면 버려야 한다. 그러므로 해석기는 어느 순서로 하든 필요하다.
- **dex.** dex2oat가 만드는 arm64 코드를 다시 번역하는 길과 dex2oat가 바로 wasm을 만드는 길이 있다. 뒤쪽이 빠를 것으로 보지만 [추론], ART의 코드 생성기 하나를 새로 쓰고 Android 판마다 옮겨야 한다. 앞쪽은 `.so`의 번역기를 그대로 쓴다.
- **모듈 캐시.** Chrome은 스트리밍으로 컴파일한 128 kB 넘는 모듈의 기계어를 저장한다 [문서, 날짜 없음]. 주소(URL)가 열쇠이므로 모듈을 주소로 내려 주어야 한다. 설치 때 만든 모듈은 서비스 워커의 응답으로 줄 수 있으나 캐시가 되는지는 확인하지 못했다. Safari는 확인하지 못했다.

**재기 전의 권고.** 시스템 이미지는 빌드 때, 앱의 `.so`와 dex2oat의 결과는 설치 때 번역하고, 나머지는 해석기가 받는다. 순서는 해석기를 먼저 둔다. 해석기가 있어야 프로세스가 돌고, 번역한 코드가 맞는지 견줄 기준이 되기 때문이다. 실행 중 번역은 넣지 않고 시작한다. 이득이 해석의 두 배쯤이고, 그 코드가 프로세스마다 메모리를 쓰기 때문이다. dex2oat의 wasm 생성기는 첫 값을 잰 뒤에 정한다.

**결정에 필요한 측정.** CI의 러너에서 헤드리스 Chrome과 Firefox로 잰다. 기준은 같은 러너의 네이티브다.

| 경우 | 방법 |
| --- | --- |
| 1. 소스에서 wasm | `clang`으로 컴파일 |
| 2. arm64를 해석 | 이미 있는 도구를 그대로 쓴다. 재는 데만 쓰고 저장소에 넣지 않는다 |
| 3. arm64를 미리 번역, 접근 검사 없음 | elfconv(Apache-2.0)를 그대로 쓴다 |
| 4. 3에 3.2의 표 검사를 더한 것 | 번역된 코드의 메모리 접근마다 검사를 넣는다. 도구로 안 되면 1에 넣어 재고 어림이라고 적는다 |
| 5. 실행 중 번역 | 이미 있는 도구로 되면 잰다 |

프로그램은 셋이다. 계산이 많은 것, 메모리 접근이 대부분인 것(3.2의 표가 드러난다), 간접 호출이 많은 것(4절의 꼬리 호출과 주소 찾기가 드러난다). 저마다 시간, 모듈의 크기, 프로세스의 메모리(개인과 한 번만 센 공유), 브라우저의 컴파일 시간을 적는다.

### 7. `arch/hosted`를 wasm으로

| `arch/hosted`의 일 | wasm에서 | 근거 |
| --- | --- | --- |
| 커널 메모리(`memory_base`, `memory_size`) | 공유 `WebAssembly.Memory` 하나. 커널 이미지와 직접 매핑이 그 안에 있다 | [추론] |
| 호스트 표(`struct hosted_host`) | 부르는 칸마다 wasm import 함수. C가 import의 주소로 표를 채운다. 칸의 순서와 뜻은 `host_table.calls` 그대로다 | [추론] |
| `vmalloc`(`kernel_map`) | 선형 메모리의 페이지는 다른 주소에 겹쳐 붙일 수 없다. `vmalloc`은 이어진 물리 페이지를 받아 직접 매핑의 주소를 준다. 큰 할당은 조각난 메모리에서 실패할 수 있다. BPF 아레나와 링 버퍼(두 번 매핑)는 켜지 못한다 | unkernel이 같은 방법 [문서] |
| 커널 스택과 작업 전환(`hosted_switch_stack`) | 작업마다 JSPI 스택. C의 스택(주소를 넘기는 변수)은 지금처럼 커널 스택 페이지에 있다 | unkernel [문서] |
| 인터럽트 | 지금의 대기 낱말(`pending`)을 커널이 인터럽트를 켤 때, `cpu_relax()`에서, 게스트 코드가 루프를 돌아갈 때 본다. 밖에서 끊을 수 없다 | [추론] |
| 쉬기와 타이머 | `Atomics.wait`에 다음 타이머까지의 시간을 준다. 되풀이해 묻지 않는다 | [추론] |
| CPU | Worker 하나가 CPU 하나로 시작한다. 프로세스가 생기면 4절의 (나) | [추론] |
| 커널이 잘못된 주소를 만졌을 때(`fault_continue`) | 메모리 안이면 트랩이 없다. `copy_from_kernel_nofault`는 범위를 비교한다. 널 포인터 읽기는 잡히지 않으므로 첫 페이지를 비워 두고 시험 때 값을 확인한다 | [추론] |
| `struct page`의 배열 | 메모리가 하나로 이어지므로 가상 배열(vmemmap) 대신 이어진 배열을 쓴다. 시작할 때 모두 채우므로 1 GiB에 16 MiB가 든다(5.4) | [추론] |
| 링크(`vmlinux.lds.S`) | `wasm-ld`는 링커 스크립트를 받지 않는다. 섹션의 순서와 `__start_`, `__stop_` 심볼을 빌드 도구가 만들어야 한다 | unkernel과 linux-wasm은 `wasm-ld`를 고쳤다(Apache-2.0) [문서] |
| 원자 연산과 배리어 | wasm의 원자 연산(순차 일관성). `__atomic` 내장 함수로 충분하다 | [추론] |
| 되짚기(stacktrace), BPF JIT, kprobes | 없다. 커널이 이미 선택으로 두는 기능이다 | [추론] |

- **두 가지로 빌드하기.** 정책과 진짜 커널의 코드는 갈라지지 않는다. 기계에 닿는 것만 `*_x86_64`, `*_arm64` 옆의 `*_wasm` 파일로 둔다. iOS에서 커널을 네이티브로 두기로 하면 지금의 arm64 빌드가 그것이다.
- **게스트의 ABI.** 게스트 프로그램은 arm64다. wasm 커널의 `pt_regs`, 시스템 콜 번호, `sigcontext`는 arm64의 것을 쓴다.
- **브라우저 조건.** 공유 메모리에 COOP/COEP가 필요하다. JSPI는 Chrome과 Edge 137, Firefox 153, Safari 27부터다 [문서].

### 8. 다음

1. 커널을 wasm으로 빌드해 헤드리스 브라우저에서 부팅한다. 4절과 6절의 답과 무관하다.
2. 브라우저에서 잰다: 놓은 메모리가 언제 돌아오는지(`Atomics.wait`로 선 Worker, `Atomics.waitAsync`로 기다리는 Worker, 끝낸 Worker), 만들 수 있는 메모리의 수, 커널 인스턴스를 가진 빈 Worker 하나의 메모리, `Atomics`로 깨우는 왕복, JSPI 전환, 5.1의 호출 하나, 메모리를 옮기는 시간.
3. 6절의 다섯 경우를 잰다.
4. 소유자가 그 값을 보고 6절을 정하면 게스트 프로세스 하나를 돌린다.

**소유자가 정할 것.** 앱 코드를 돌리는 방식 하나다. 6절의 값을 잰 뒤에 정한다(2026-12-23).

**확인하지 못한 것.** 실제 브라우저에서의 모든 수치, 놓은 메모리가 돌아오는 때, 앱마다의 프로세스 수, Firefox의 메모리 수, Safari의 모듈 캐시, 번역된 모듈의 크기, 인스턴스 사이 호출의 값, WKWebView에서 같은 조건이 서는지(R146), 커널 전체가 `wasm64` 대상으로 컴파일되는지.

## R151. 브라우저에서 게스트의 Vulkan을 WebGPU로 돌리기: 스트림을 푸는 방법, 실행기, 캔버스에 보이기 (2026-12-23)

**질문.** 브라우저 호스트에서도 게스트는 다른 호스트와 같은 gfxstream 스트림을 낸다(D4, D40). 그 스트림을 wasm에서 무엇으로 풀고, Vulkan을 WebGPU로 어떻게 돌리며, 태스크의 화면을 읽어 오지 않고 어떻게 캔버스에 보이는가? R146 8절은 WebGPU에 없는 기능을 어떻게 할지 정했다. 여기서는 그 표를 구현할 때 드러난 것과 고른 방법을 적는다. 커널과 프로세스는 R150이 다룬다.

**기준과 방법.** 2026-12-23. 소스를 읽고 `dsx/hal/graphics/webgpu`를 썼다. 브라우저에서 실행한 값은 아직 없다. 근거 표시는 R146과 같다: [문서], [소스], [추론].

**읽은 것.**

- gfxstream d047a57228332d995d36600792fa9ccc26cf8ae6(네이티브 렌더러와 같은 고정 판)의 `host/vulkan/VkDecoder.cpp`, `VkDecoderGlobalState.cpp`, `cereal/common/goldfish_vk_*`, `codegen/vulkan`, `host/renderControl_dec`, `guest/`의 인코더.
- wgpu와 naga 30.0.2의 소스, WebGPU 명세 https://www.w3.org/TR/webgpu/ , WGSL 명세 https://www.w3.org/TR/WGSL/ .
- unkernel(https://github.com/pithings/unkernel, 0f20c0710b13033d052ebf693d8bf69aa5c400b8, 2026-12-22)의 `js/core/vk*.ts`, `.agents/vk.md`, https://docs.unkernel.dev/raw/sdk/graphics.md .

### 1. 스트림을 푸는 방법

| 방법 | 장점 | 문제 |
| --- | --- | --- |
| gfxstream의 호스트 디코더를 wasm으로 빌드 | 푸는 코드가 네이티브와 같다 | 디코더는 함수 표로 진짜 Vulkan 드라이버를 부른다. 그 아래의 `VkDecoderGlobalState.cpp`(약 10,500줄)는 외부 메모리, 호스트 스레드, 매핑된 포인터를 전제한다 [소스]. 브라우저에는 셋 다 없으므로 Vulkan 드라이버 하나를 C 함수로 새로 써야 한다. 호출마다 멈추고 기다리는 모양이라 `mapAsync`를 기다릴 수 없고, 스레드나 JSPI가 필요하다 [추론] |
| 같은 레지스트리에서 Rust 디코더를 생성 | 필요한 호출만 들어간다. 기다림이 `await`가 된다. 드라이버의 C 경계가 없다 | 바이트의 모양이 gfxstream과 어긋나면 안 된다 |

**생성하는 쪽을 골랐다.** 어긋남은 이렇게 막는다. `extract_schema.py`가 고정 판의 gfxstream이 생성한 호스트 코드를 읽어 구조체와 호출마다 바이트의 모양을 한 줄로 적고(`stream.schema`), `build.rs`가 그 줄을 Rust로 바꾼다. 모르는 문장을 만나면 스크립트가 멈추므로 상위 판이 모양을 바꾸면 지나치지 않는다. CI는 네이티브 렌더러의 `fetch.sh`에 적힌 판을 받아 `--check`로 견준다.

스트림에서 확인한 사실 [소스]:

- 연결은 클라이언트 플래그 4바이트로 시작하고, 패킷은 `opcode`, `길이`(머리 8바이트 포함), 내용이다. Vulkan 패킷의 내용은 순서 번호로 시작한다. 번호는 프로세스마다 하나로 이어지므로, 스레드마다 다른 연결의 호출을 이 번호로 줄 세운다.
- `vkFlushMappedMemoryRanges`의 메모리 내용은 패킷의 길이에 들어가지 않고 뒤에 따라온다. `vkInvalidateMappedMemoryRanges`의 답은 범위마다 크기와 내용이다. 크기 0은 바뀌지 않았다는 뜻으로 쓸 수 있다.
- 디스크립터 셋은 게스트가 미리 받은 번호로 스스로 할당하고, 제출할 때 `vkQueueCommitDescriptorSetUpdatesGOOGLE`로 한꺼번에 알린다.

### 2. 라이선스

| 코드 | 라이선스 | 쓰는 모양 |
| --- | --- | --- |
| gfxstream | Apache-2.0 | 바이트의 모양만 읽는다. 코드는 넣지 않는다 |
| `vk.xml` | Apache-2.0 또는 MIT | 상수의 값과 이름 |
| wgpu, naga 30.0.2 | MIT 또는 Apache-2.0 | 의존성. wgpu는 웹 백엔드만 켠다 |
| texture2ddecoder 0.1.2 | MIT 또는 Apache-2.0 | 의존성. GPU에 없는 ASTC와 ETC2를 푼다 |
| wasm-bindgen, web-sys, js-sys | MIT 또는 Apache-2.0 | 의존성 |
| unkernel | 기본 GPL-2.0-or-later, `js/`와 `web/`은 MIT | 아무것도 가져오지 않았다. `vk/naga`, `vk/icd`, `vk/PROTOCOL.md`는 GPL이라 이 저장소에 넣을 수 없다 |

### 3. 선례: unkernel

unkernel은 게스트의 GL을 virglrenderer로 WebGL2에, Vulkan을 WebGPU에 돌린다 [문서].

| | unkernel | 이 실행기 |
| --- | --- | --- |
| 게스트 드라이버 | 자기 ICD(C) | gfxstream의 게스트 드라이버. 모든 호스트가 같은 이미지를 쓴다 |
| 프로토콜 | 자기 것. 명령 목록을 JSON으로 vsock에 보낸다 | gfxstream의 스트림 |
| 실행기 | TypeScript와, 셰이더용 naga wasm(약 0.9 MB) | Rust 하나. naga가 같은 모듈 안에 있다 |
| Vulkan 판 | 1.2 | 1.1과 Android가 쓰는 확장 |
| 화면 | 읽어 와서 보인다. 외부 버퍼를 쓰는 Wayland 창만 예외다 | 언제나 GPU 안에서 캔버스로 복사한다 |
| 알리지 않는 것 | 기하, 테셀레이션, 선형 이미지, `robustBufferAccess`, `logicOp`, 선 채우기, 굵은 선, int16, int64, f64, 파이프라인 통계, sparse | 기하, 테셀레이션, 선형 이미지, 텍셀 버퍼, `logicOp`, 선 채우기, 굵은 선, int64, f64, 파이프라인 통계, sparse. `robustBufferAccess`와 int16은 알린다 |
| WebGPU와 다른 상태 | 로그 한 줄을 남기고 비슷하게 그린다: 채우기 방식, `logicOp`, 다른 형식의 뷰, 간접 fan을 목록으로, 테두리 색을 가장자리로, 정규화하지 않은 좌표를 무시, 여러 층을 첫 층에 | 비슷하게 그리지 않는다. 셰이더나 여러 번의 패스로 똑같이 하거나, 알리지 않거나, 만들 때 거절한다 |

마지막 줄이 가장 큰 차이다. 앱이 틀린 그림을 받으면 앱도 사용자도 까닭을 알 수 없다. 거절을 받으면 앱은 자기가 가진 다른 길로 간다(FR-50).

unkernel이 열린 문제로 적은 것 가운데 둘은 우리에게도 있다. 바인드 그룹이 4개뿐인 것과 단계당 저장 버퍼가 적은 것이다. 우리는 `maxBoundDescriptorSets` 4와 어댑터의 한도에서 하나를 뺀 수를 그대로 알린다.

### 4. 게스트의 스트림이 wasm을 떠나는 곳

iOS 앱 호스트는 이 실행기를 쓰지 않고 앱 프로세스의 gfxstream과 MoltenVK로 그린다(D40, R146 9절). 그래서 두 호스트의 경계를 같은 곳에 둔다. 경계는 **게스트 연결 하나의 바이트 그대로**다(`link.rs`). 실행기는 그 뒤에서 처음 푼다.

- 브라우저: 연결마다 `MessagePort` 하나로 바이트가 그래픽 Worker에 온다.
- iOS: 같은 바이트를 네이티브 렌더러의 `dsx_gfx_serve_stream`과 `dsx_gfx_process_pipe`에 넘긴다. wasm 쪽은 바뀌지 않는다.

### 5. WebGPU에 없는 것을 하는 방법

R146 8절의 표를 따르고, 그 표가 비워 둔 곳을 이렇게 채웠다.

| 일 | 방법 |
| --- | --- |
| 셰이더 | naga로 SPIR-V를 읽고, naga의 중간 표현을 고친 뒤 WGSL로 쓴다. 드라이버의 값(y 뒤집기, 깊이 범위, 뷰 번호, push constant, 텍스처 정보)은 네 번째 그룹의 버퍼 하나에 둔다. 앱에 셋 네 개를 알리므로, 그 그룹을 앱이 쓰면 바인딩 번호 끝자리를 나눠 쓴다 |
| push constant | 모두 드라이버의 버퍼로 보낸다. R146의 표는 64바이트까지 즉시 데이터를 쓰자고 했으나, 그러면 셰이더마다 길이 둘이 된다. 이득은 재고 나서 본다 |
| 고정된 상태에 있는 값 | 동적 상태와 렌더 패스의 모양마다 파이프라인을 만든다. 만든 것은 게스트의 파이프라인 객체가 갖고 그것과 함께 없어진다. 따로 둔 캐시는 없다 |
| 컴포넌트 바꾸기, 테두리 색, YCbCr | 셰이더에서 한다. 텍스처마다 다섯 낱말로 알려 준다. 바꿀 것이 없는 텍스처는 보통 길로 읽는다 |
| 서브패스와 입력 첨부 | 서브패스마다 패스 하나. 앞 서브패스의 그림을 텍스처로 읽는다. MSAA resolve와 끝의 저장도 그에 맞춘다 |
| 매핑된 메모리 | 게스트가 flush로 보낸 바이트는 바로 버퍼에 쓴다. invalidate에는 마지막으로 보낸 뒤 GPU가 쓴 범위가 있을 때만 내려 받아 답한다 |
| 세마포어 | 큐가 하나이므로 일의 순서가 된다. 바깥으로 넘기는 것(ColorBuffer)은 앱의 일이 GPU에 넘어간 뒤에 합성이 시작되게 한다 |
| 펜스와 기다리기 | `onSubmittedWorkDone`이 끝을 알린다. 되풀이해 묻지 않는다 |
| draw count | 최대 수만큼 그리되, 컴퓨트로 넘는 것의 인자를 0으로 만든다 |
| 오류 | WebGPU의 오류 범위(error scope)를 제출마다 본다. 잡히면 장치를 잃은 것으로 게스트에 알린다. 틀린 그림을 계속 내지 않는다 |

**알리지 않거나 거절하는 것** (R146 8절의 표에 없던 것):

- **텍셀 버퍼와 선형 이미지.** WebGPU에 대응하는 것이 없다.
- **깊이와 스텐실이 함께 있는 24비트 형식의 복사.** WebGPU가 깊이 쪽의 복사를 금한다 [문서]. 형식은 알리되 복사 기능은 알리지 않는다.
- **외부 버퍼(이미지가 아닌 것).** ColorBuffer만 프로세스 사이에서 나눈다.
- **상수 색과 상수 알파를 함께 쓰는 섞기.** WebGPU의 섞기 상수는 하나다. 그런 파이프라인은 만들 때 거절한다.
- **크기가 다른 첨부를 함께 쓰는 패스.** WebGPU는 첨부의 크기가 모두 같아야 한다 [문서].
- **DSX의 YUV 직접 합성.** 이 확장을 알리지 않으므로 SurfaceFlinger가 YUV 레이어를 스스로 그린다.

### 6. 캔버스에 보이기

- hwcomposer의 합성 요청을 실행기가 렌더 패스 하나로 그리고, 결과(ColorBuffer의 텍스처)를 그 화면의 `OffscreenCanvas` 텍스처로 **복사 한 번**에 옮긴다. 둘 다 GPU 안에 있어 읽어 오지 않는다.
- 언제 보이는지는 창 계층의 규칙(`dsx/window/compositor`의 `frame_gate`, `frame_damage`, `frame_buffers`) 그대로다. 페이지가 `requestAnimationFrame`으로 부르면 그때까지 온 가장 새 프레임을 보인다. 바뀐 곳이 없는 프레임은 보이지 않는다.
- **바뀐 곳만 복사할 수는 없다.** WebGPU 캔버스의 텍스처는 프레임마다 빈 것으로 온다 [문서]. 그래서 바뀐 곳은 보일지 말지를 정하는 데만 쓰고, 보일 때는 창의 내용 전체를 옮긴다.
- 그 규칙을 `dsx-window` 크레이트가 아니라 파일(`#[path]`)로 가져온다. 그 크레이트는 데스크톱의 의존성을 데려오는데 wasm에서는 빌드되지 않는다. 사본은 만들지 않았다.
- 창을 숨기면 캔버스를 1x1로 줄여 그 메모리를 돌려준다.

### 7. 시험

- 호스트에서: 패킷 풀기와 순서, 셰이더 바꾸기(나온 WGSL을 naga로 다시 읽어 검사), 압축 텍스처 풀기, 알리는 기능, 합성의 좌표. 프레임을 보일지 정하는 규칙은 `dsx-window`의 시험이 지킨다.
- 브라우저에서(`test-webgpu.yml`, 손으로 시작): 헤드리스 Chrome의 WebGPU(SwiftShader)에 게스트의 스트림을 넣고 나온 그림의 픽셀을 본다. 삼각형, 텍스처, 서브패스, 컴퓨트, 합성과 캔버스, 알리지 않은 기능의 거절.
- **이 스트림은 시험이 같은 배치에서 스스로 쓴 것이다.** 진짜 게스트 드라이버에서 녹음한 것이 아니다. 배치가 gfxstream과 같은지는 1절의 `--check`가 지키지만, 게스트가 실제로 어떤 호출을 어떤 순서로 하는지는 녹음해야 안다. 네이티브 렌더러의 `dsx_gfx_serve_stream`이 받는 바이트를 이미지 시험에서 적어 두면 된다.

### 결정

1. 디코더는 고정 판 gfxstream의 배치에서 Rust로 생성한다. gfxstream의 호스트 디코더는 wasm으로 빌드하지 않는다.
2. 실행기는 브라우저 호스트에만 쓴다. 경계는 게스트 연결의 바이트이고, iOS는 같은 바이트를 네이티브 렌더러에 넘긴다.
3. 비슷한 그림으로 대신하지 않는다. 똑같이 할 수 없는 것은 알리지 않거나 만들 때 거절한다.
4. 화면은 GPU 안에서 캔버스로 복사한다.

**확인하지 못한 것.** 실제 GPU에서의 속도와 메모리, SwiftShader가 아닌 WebGPU에서의 그림, 진짜 Android 게스트의 스트림, Firefox와 Safari, ANGLE이 셋 네 개와 이 확장들로 GLES 3.2까지 여는지.

## R152. Linux arm64 호스트의 게스트 프로세스: arm64에서 다른 것, 하드웨어 중단점, 16 KiB 쪽 (2026-12-23)

Linux arm64 호스트에서 게스트 프로세스를 x86_64와 같은 방식(호스트 프로세스 하나, seccomp 필터, SIGSYS 처리기, 격리 칸 없음)으로 돌린다(FR-49). arm64에서 무엇이 다른지, 디버거의 하드웨어 중단점을 호스트가 줄 수 있는지, 호스트의 쪽이 16 KiB나 64 KiB면 어떻게 되는지를 찾았다.

**방법.** Linux v6.12의 소스(`arch/arm64/kernel/signal.c`, `syscall.c`, `ptrace.c`, `pointer_auth.c`, `hw_breakpoint.c`, `arch/x86/kernel/ptrace.c`, `traps.c`, `hw_breakpoint.c`, `kernel/ptrace.c`, `kernel/events/core.c`, `security/yama/yama_lsm.c`)와 고정한 게스트 커널(ACK `android17-6.18-2026-12`, `5bdf44a6fa30`)을 읽었다. 배포판의 기본값은 각 배포판의 소스에서 읽었다. 여기의 어느 것도 arm64 컴퓨터에서 재지 않았다. 아래의 [추론]은 소스에서 끌어낸 판단이다.

### 1. arm64에서 다른 것

| 무엇 | Linux arm64가 하는 일 | 그래서 |
|---|---|---|
| 시스템 콜의 첫 인자 | SIGSYS를 전할 때 커널은 `x0`을 결과로 본다. 값이 -512, -513, -514, -516이면 콜을 다시 하도록 `pc`를 되돌리거나 `x0`을 `-EINTR`로 덮는다(`do_signal`) | 필터의 답(`si_errno`)에 첫 인자의 아래 절반이 그 값인지를 담고, 처리기가 `x0`과 `pc`를 되살린다 |
| 시그널에서 돌아오기 | `SA_RESTORER`가 없으면 vDSO의 코드로 돌아간다. 게스트 프로세스에는 호스트의 vDSO가 없다 | 처리기를 등록할 때 `[host]` 안의 돌아오는 코드를 준다 |
| 벡터 레지스터 | 프레임의 기록(`fpsimd_context`, `sve_context`, 넘치면 `extra_context`)이다. SVE의 길이는 스레드마다 바꿀 수 있다 | 기록을 읽고 다시 쓴다. 길이는 프로세스를 시작할 때 하나로 정한다(`PR_SVE_SET_VL`, `ONEXEC`) |
| 포인터 서명(PAC) | 키는 호스트 커널이 프로세스마다 정하고 아무도 고를 수 없다. 게스트의 fork는 다른 호스트 프로세스이므로 부모가 서명한 주소를 자식이 확인하지 못한다 | 주소 키를 끈다(`PR_PAC_SET_ENABLED_KEYS`, Linux 5.13). 끈 키의 명령은 아무 일도 하지 않으므로 서명하는 코드도 그대로 돈다. 게스트 커널은 PAC가 없다고 말한다. PAC가 있는데 끌 수 없는 커널이면 시작할 때 거절한다 |
| 태그 붙은 주소 | 스레드가 `PR_SET_TAGGED_ADDR_CTRL`로 켜야 커널이 받는다 | 게스트가 켜면 그 스레드의 호스트 스레드에도 켠다. 호스트 관리자가 막았으면(`abi.tagged_addr_disabled`) 호스트가 맡은 콜만 그런 주소를 거절한다 |
| 한 명령씩 돌기 | `PSTATE.SS`를 프로그램이 켤 수 없다 | 명령을 `[host]`의 자리에 베껴 하나만 돌리거나, 자리를 묻는 명령은 값을 계산한다(`step_aarch64.rs`) |
| 주소의 폭 | 39, 42, 47, 48비트가 있다. Raspberry Pi OS의 4 KiB 커널은 39비트다 | 시작할 때 재어 게스트의 주소 공간과 무작위 비트 수를 맞춘다. 커널 메모리를 붙이고 남는 주소가 절반이 안 되면 이유를 말하고 거절한다 |
| 코드가 읽는 ID 레지스터 | 코드의 `mrs`에 호스트 커널이 답한다 | 게스트 커널의 `AT_HWCAP`에는 PAC, SME, MTE, BTI가 없지만, `mrs`로 직접 읽는 코드는 호스트의 값을 본다. PAC의 키를 꺼 두었으므로 그 값을 믿고 서명해도 돈다 |

### 2. 하드웨어 중단점

게스트의 디버거가 중단점을 걸면 게스트 커널은 성공을 말했지만 호스트가 스레드에 레지스터를 주지 않아 아무 일도 일어나지 않았다. 처음부터 있던 결함이고, Linux 호스트의 트랩을 더한 커밋(`4f76c6b32`)의 `Reply::SetDebug(_) => Request::DebugSet { taken: false }`가 그 자리다.

| 길 | 찾은 것 |
|---|---|
| 스레드가 스스로 `perf_event_open`(`PERF_TYPE_BREAKPOINT`, `attr.sigtrap`, Linux 5.13) | 커널 자체는 `perf_event_paranoid`가 2여도 `exclude_kernel`이면 자기 스레드에 허락한다. Fedora의 커널(kernel-ark)은 2다. Debian 13은 3이고(`CONFIG_SECURITY_PERF_EVENTS_RESTRICT=y`), 3 이상이면 `CAP_SYS_ADMIN`이 없는 프로그램을 모두 거절한다. Ubuntu에도 같은 일을 하는 4단계가 있다. 그 기본값은 소스에서 확인하지 못했다. 컨테이너의 필터도 이 콜을 막는다 |
| 시작한 프로세스가 `ptrace`로 디버그 레지스터를 쓰기(`PTRACE_POKEUSER`, arm64는 `NT_ARM_HW_BREAK`, `NT_ARM_HW_WATCH`) | 자기 자식이면 Yama의 기본(`ptrace_scope` 1)이 허락한다. `PTRACE_DETACH`는 중단점을 지우지 않는다(`ptrace_disable`은 한 명령씩 돌기만 끈다). 만나면 커널이 그 스레드에 `SIGTRAP`(`TRAP_HWBKPT`)을 준다 |

**결정.** `ptrace`를 쓴다. 디버거가 중단점을 걸 때만 게스트 스레드를 잠깐 붙잡아(`PTRACE_SEIZE`, `PTRACE_INTERRUPT`) 레지스터를 쓰고 놓는다. 그 스레드는 그때 커널의 답을 기다리고 있다. 디버깅하지 않는 프로세스에는 추적자도, 콜도, 메모리도 더 들지 않는다.

- 컨테이너 안에서는 `ptrace`가 막혀 있고, 그대로 둔다(FR-52). 컨테이너를 시작한 프로그램이 대신 한다. 압력 파일을 열어 주는 소켓으로 묻고, 컨테이너의 네임스페이스에 들어간 프로세스가 쓴다. 그 소켓으로 물을 수 있는 것은 셋이다. 레지스터가 몇 개인지, 어느 중단점에 걸렸는지, 레지스터를 넣거나 지우는 일이다. 다른 `ptrace` 요청은 없다. 안에서 준 번호는 믿지 않는다. 컨테이너의 `/proc`에서 그 스레드가 커널 프로세스의 자식이고, 커널 프로세스 자신이 아니며, 커널 프로그램 옆의 `dsx-process-host`를 돌리는지 본다. 붙잡은 뒤에 한 번 더 본다. 개수는 시작한 프로그램이 자기 자식 하나를 만들어 잰다.
- 컨테이너의 첫 프로세스가 따로 있으면 그 프로세스는 호스트의 PID 네임스페이스에 있다. 그래서 그 pidfd로 `setns(CLONE_NEWPID)`를 하면 호스트의 네임스페이스에 들어가고, 안에서 준 번호가 호스트의 프로세스를 가리킨다. `/proc/<pid>/ns/pid_for_children`에 들어가야 한다 [소스: `kernel/nsproxy.c`의 `validate_nsset`, `kernel/pid_namespace.c`].
- x86-64의 시그널은 네 중단점 가운데 어느 것인지 말하지 않는다. 만났을 때 `DR6`을 같은 길로 읽는다. arm64는 시그널의 주소로 안다.
- 호스트의 중단점이 모자라거나 호스트가 `ptrace`를 막으면(`ptrace_scope` 3) 게스트의 디버거는 `ENOSPC`를 받는다. 중단점이 모두 쓰이는 실제 컴퓨터와 같다.
- arm64의 중단점 수는 코드가 읽는 `ID_AA64DFR0_EL1`에 없으므로(커널이 늘 같은 값을 준다) `NT_ARM_HW_BREAK`의 `dbg_info`에서 읽는다.

### 3. 쪽이 16 KiB나 64 KiB인 호스트

지금은 시작할 때 이유를 말하고 거절한다. Raspberry Pi 5의 기본 커널(`kernel_2712.img`)과 Asahi Linux가 16 KiB이므로 이것으로 끝난 일이 아니다.

**막는 것.** 게스트의 쪽은 4 KiB다(INTENT D1). 이 방식에서는 게스트의 매핑 하나가 호스트의 `mmap` 하나인데, 호스트는 16 KiB보다 작게 매핑하지 못한다. 한 호스트 쪽 안의 4 KiB 넷은 서로 다른 파일, 서로 다른 공유 메모리, 서로 다른 권한일 수 있다.

- 베껴서 모으면 공유 메모리와 파일의 쪽이 갈라진다. 한 프로세스가 쓴 것을 다른 프로세스가 보지 못한다.
- 권한을 합치면 읽기 전용 쪽과 보호 쪽이 쓰인다. ELF의 세그먼트와 스택의 보호 쪽이 그렇다.
- 넷 중 하나라도 다르면 그 쪽을 닫아 두고 닿을 때마다 흉내 내면 코드의 읽기와 쓰기를 소프트웨어로 돌리게 된다.

**macOS는 어떻게 하나(R144).** 게스트 코드가 격리 칸 안에서 돈다. 격리 칸의 첫째 단계 표는 4 KiB 단위라 호스트의 16 KiB 블록 안 어느 4 KiB든 가리킨다. 커널이 자기 주소에 만드는 창은 `dsx/kernel/linux/macos/`의 고침으로 16 KiB에 맞춘다.

| 길 | 되는가 | 값 |
|---|---|---|
| 게스트 커널도 16 KiB로 | 배포판의 arm64 프로그램은 64 KiB로 정렬되어 대개 돈다 [추론]. 4 KiB로 정렬된 Android 앱은 backcompat 모드로만 돈다. 소유자가 macOS에서 같은 이유로 받지 않았다(R144) | 앱 호환성 |
| 지금 방식에서 흉내 | 위의 이유로 안 된다 | |
| KVM을 격리 칸으로 | 된다 [추론]. macOS의 격리 칸과 같은 모양이다. 게스트 프로세스마다 호스트 프로세스 하나, 그 안의 KVM이 앱의 코드만 돌린다. 둘째 단계는 호스트의 쪽(16 KiB), 첫째 단계는 4 KiB다. 프로세서가 4 KiB 단위를 지원해야 하고, Apple silicon과 Cortex-A76은 지원한다 | 아래 |
| 호스트 커널을 4 KiB로 | Raspberry Pi는 `kernel=kernel8.img`로 일반 커널을 고를 수 있다. Asahi는 16 KiB만 쓴다 | 사용자가 호스트를 바꾼다 |

**될 길은 KVM 격리 칸이다. 지을지는 소유자가 정한다(미정).** 정해질 때까지 16 KiB와 64 KiB 호스트는 시작할 때 거절하고, Raspberry Pi에서 벗어나는 길(`kernel=kernel8.img`)을 메시지에 적는다. Asahi의 `muvm`도 4 KiB 프로그램을 돌리려고 KVM(libkrun)을 쓴다. 다만 `muvm`은 게스트 커널까지 VM에 넣고, 이 길은 앱의 코드만 넣으므로 VM이 아니다(D1의 격리 칸).

- **지을 것.** macOS의 격리 칸(`compartment.macosArm64.rs`)과 같은 표면을 KVM으로 지은 Linux 파일, 블록과 빽빽한 자리로 붙이는 메모리(macOS의 `own`, `window`, `pool`에 있는 규칙을 공통으로 옮긴다), macOS용 고침을 넣은 arm64 커널 이미지, 컨테이너에 `/dev/kvm`을 주는 일.
- **드는 것.** 시스템 콜마다 `KVM_RUN`에서 나온다. 호스트 커널이 바로 하던 읽기와 쓰기도 한 번 나왔다 들어가므로 4 KiB 호스트보다 느리다. 프로세스마다 VM 구조체와 둘째 단계 표가 든다. 앱의 메모리는 지금처럼 그 호스트 프로세스의 보통 메모리다. 풀이나 예약은 생기지 않는다. 커널 안 매핑은 R144처럼 vmalloc 영역마다 최대 12 KiB가 는다.
- **잃는 것.** `/dev/kvm`이 없는 16 KiB 호스트(중첩 가상화가 없는 가상 머신)는 계속 거절한다.
- 4 KiB 호스트는 이 길을 쓰지 않는다. 하이퍼바이저 없이 돌고 콜이 더 빠르다.

값은 16 KiB 컴퓨터에서 잰 것이 아니다. 짓기 전에 Raspberry Pi 5의 기본 커널에서 `KVM_RUN` 왕복과 빈 VM 하나의 메모리를 잰다.

### 4. 호스트가 하는 콜과 게스트의 메모리 (x86_64도 같다)

통과한 콜은 호스트 커널이 하고, 호스트 커널은 게스트 커널이 가져다 놓은 쪽만 안다. 아직 닿지 않은 쪽과 fork 뒤 아직 베끼지 않은 쪽에서는 EFAULT가 나거나 읽기가 짧게 끝난다. CI에서 둘 다 났다. x86_64는 fork 뒤의 `clock_gettime`(51286615741, 상태 93, 원인은 로그와 코드에서 끌어낸 판단), arm64는 첫 `futex`(51279445418, 상태 111)다.

- **메모리를 쓰는 콜은 처리기가 한다.** EFAULT나 짧은 결과가 나오면 콜을 통째로 게스트 커널에 보낸다. 게스트 커널이 쪽을 가져오고 콜을 한다.
- **futex의 줄은 둘로 나뉜다.** 프로세스 안의 futex(`FUTEX_PRIVATE_FLAG`)는 호스트의 줄에 선다. 호스트가 주소로 구별하므로 쪽이 옮겨져도 같다. 그 밖의 futex는 게스트 커널의 줄에 선다. 호스트는 그것을 쪽의 자리로 구별하는데, 게스트 커널은 직접 입출력 같은 일에서 쪽을 프로세스와 자기 사이로 옮긴다. 그 사이에 잠든 스레드에는 깨우기가 닿지 않는다.
- R153의 "기다리는 줄은 호스트 커널에 하나다"는 이제 프로세스 안의 futex에만 맞다.
- **남은 것.** 장치 요청(`ioctl`)의 EFAULT는 그대로 프로그램에 간다. 요청이 가리키는 메모리는 장치만 안다.

시험은 썼고 아직 돌리지 않았다.

출처: [Linux v6.12](https://github.com/torvalds/linux/tree/v6.12), [Debian의 perf 제한 패치](https://salsa.debian.org/kernel-team/linux/-/blob/debian/6.12/trixie/debian/patches/features/all/security-perf-allow-further-restriction-of-perf_event_open.patch), [Fedora kernel-ark](https://gitlab.com/cki-project/kernel-ark/-/blob/os-build/kernel/events/core.c), [Ubuntu의 perf 4단계](https://lists.snapcraft.io/archives/kernel-team/2025-November/164446.html), [Raspberry Pi config.txt](https://www.raspberrypi.com/documentation/computers/config_txt.html), [muvm](https://github.com/AsahiLinux/muvm).
## R153. 격리 칸 안에서 시간을 읽기: 호스트마다 카운터가 커널의 시계와 어떤 사이인가 (2026-12-23)

R101, R103, R107은 시간을 묻는 호출을 vDSO로 격리 칸 안에서 끝내자고 적었다. 이 절은 그 vDSO가 읽을 카운터가 커널 프로세스의 시계와 어떤 사이인지 재고, 그에 맞춘 방법을 적는다. 커널의 범용 vDSO(`lib/vdso`)를 그대로 쓰고 `arch/hosted`의 몫만 새로 쓴다.

**방법.** Windows 11 빌드 26300, Intel Core Ultra 9 185H(Family 6 Model 170, 논리 프로세서 22개), WHP. Python ctypes로 WHP를 부르고 파티션 안에서 짧은 기계어를 돌리는 탐침으로 쟀다. 커널은 android17-6.18-2026-12(`5bdf44a6fa30`)다. macOS와 Linux의 내용은 문서와 소스를 읽은 것이고 재지 않았다.

### 1. Windows x86-64

| 확인한 것 | 결과 |
| --- | --- |
| `WHvX64RegisterTscVirtualOffset` | 늘 0으로 읽히고, 쓰면 0xC0350005로 실패한다. `rdtsc`로 나왔을 때의 `VirtualOffset`도 0이다 |
| 새 파티션의 TSC | 0 가까이에서 시작한다. TSC에 호스트의 값을 써도 쓰는 사이에 지난 만큼 뒤처지고(탐침에서 100,000~250,000), 그 양을 알 수 없다 |
| `TSC_ADJUST` | 쓴 만큼 정확히 움직인다. 프로세서마다 따로이고, 나중에 만든 프로세서는 물려받지 않는다 |
| `TSC_AUX` | 쓸 수 있고 0에서 시작한다. `rdtscp`가 카운터와 한 번에 읽는다 |
| 공유 메모리로 묻고 답해 잰 차이의 범위 | 같은 코어의 두 스레드 130~210, 다른 코어 530~580, 고정하지 않으면 664~920, LP-E 코어 700~1,264 (모두 TSC 눈금, 약 3 GHz) |
| 한 파티션의 프로세서 4개 | 서로의 범위가 10 눈금 안에서 맞는다 |
| 호스트 프로세서끼리의 TSC | 같지 않다. 쌍마다 -114~+162 눈금이고, 한 쌍에서는 53 눈금(약 18 ns) 뒤로 가는 것이 보였다 |
| 진동수 | `WHvCapabilityCodeProcessorClockFrequency` 2,995,199,599, QPC로 잰 값 2,995,204,256 (1.5 ppm 차이) |
| 잔 시간 | `KUSER_SHARED_DATA`의 `InterruptTimeBias`가 `QueryInterruptTime`에서 `QueryUnbiasedInterruptTime`을 뺀 값과 같다 |
| 잠들기 전의 알림 | `PowerRegisterSuspendResumeNotification`이 권한을 낮춘 토큰에서도 등록된다. 실제로 재우지는 않았다 |

- **차이를 정확히 알 수 없다.** WHP는 오프셋을 알려 주지 않고 범위로만 잴 수 있다. 게스트의 카운터가 적어도 얼마나 뒤처졌는지(범위의 위쪽 끝)를 프로세서가 카운터 옆의 `TSC_AUX`로 말하고, vDSO가 그만큼 더한다. 그러면 읽은 값은 호스트보다 앞서지 않고, 뒤처짐은 정한 폭을 넘지 않는다.
- **`TSC_ADJUST`로 옮기지 않는다.** 처음에는 카운터를 `TSC_ADJUST`로 옮겼다. 이 레지스터는 Intel에만 있고 가상 머신에는 없을 수 있어, 그런 컴퓨터는 모두 시스템 콜로 남는다. CI의 Windows 러너 두 대(실행 51286621768)에서는 이 방법으로 한 번도 재지 못했다. 이 레지스터가 없어서인지, 첫 실행이 끝나기 전에 기다리기를 그만두어서인지(아래)는 로그가 말하지 않는다. 둘 다 없앴다. `TSC_AUX`만 쓰면 `rdtscp`가 있는 모든 컴퓨터에서 같은 방법이 된다. `TSC_AUX`의 아래 18비트가 뒤처진 양(64눈금 단위, 3 GHz에서 5.6 ms까지)이고, 위 14비트가 회차다. 그보다 멀면(잔 뒤 등) TSC에 호스트의 값을 한 번 다시 쓰고 잰다.
- **폭만큼 기다린다.** 읽은 뒤 카운터가 그 폭만큼 갈 때까지 돌고 나서 값을 준다. 그 뒤에 읽는 쪽은 다른 프로세스든 커널이든 더 이른 시각을 볼 수 없다. 호스트 프로세서끼리도 어긋나므로 이 기다림은 오프셋을 정확히 알아도 있어야 한다. 폭은 측정의 범위 256 ns와 프로세서끼리의 차이 64 ns, 64눈금으로 버린 나머지를 더한 약 340 ns다. 한 번 읽는 값은 약 370 ns로 보고 [추론], 시스템 콜은 R103의 나갔다 오기에 넘기기를 더한 6~10 µs다.
- **재는 값.** 프로세서를 만들 때 64번 묻고 답해 약 0.1 ms다. 프로세서를 만드는 일은 약 3 ms다. 되풀이해 재지 않는다. 새 파티션의 첫 실행은 코드가 시작되기까지 이 컴퓨터에서 1.16 ms가 걸렸다(둘째 프로세서는 0.26 ms). 그래서 답을 기다리는 시간에 한도를 두지 않고, 재는 코드가 끝났을 때만 그만둔다.
- **표시.** 잰 프로세서만 `TSC_AUX`에 지금의 회차(잔 시간에서 만든 값)를 가진다. 회차가 페이지의 것과 다르면 vDSO는 시스템 콜을 부른다. 재지 못한 프로세서도 같다. 회차는 14비트라 드물게(잠 한 번에 1/16383) 전에 있던 값이 다시 나온다. 커널 프로세스는 있던 회차를 모두 기억하고, 그런 때에는 다음에 잘 때까지 카운터를 쓰지 않는다.
- **절전.** 잠들기 전의 알림에서 커널이 자기 방법(clocksource 바꾸기)으로 카운터를 놓고, 호스트는 놓았다는 말을 듣고 나서 잠든다. 깬 뒤에 새 회차로 다시 쓴다.
- **믿지 못하는 컴퓨터.** invariant TSC, `rdtscp`, QPC가 TSC를 바로 읽는다는 표시, 게스트가 `rdtscp`를 쓸 수 있다는 WHP의 답이 모두 있어야 한다. 하나라도 없으면 처음부터 시스템 콜이다. Windows가 가상 머신 안에서 돌 때도 이 답으로 정한다. 답이 모두 있으면 커널 프로세스가 시작할 때 파티션 하나를 만들어 실제로 한 번 재고, 범위가 256 ns보다 넓으면 이유를 말하고 처음부터 시스템 콜로 정한다.

### 2. Windows arm64

게스트의 가상 카운터와 호스트의 카운터 사이의 오프셋을 WHP가 알려 주지 않고, 카운터와 한 번에 읽히는 표시(x86-64의 `TSC_AUX`)도 없다. 잰 값이 아직 맞는지 프로그램이 알 수 없으므로 `clock_gettime`의 정밀 시계는 시스템 콜로 남긴다. 거친(coarse) 시계, `time`에 해당하는 값, `clock_getres`는 페이지만 읽으므로 안에서 끝난다.

### 3. macOS arm64

`hv_vcpu_set_vtimer_offset(vcpu, 0)`이면 게스트의 `CNTVCT_EL0`가 `mach_absolute_time`이 읽는 값이다. 기다림이 필요 없다(폭 0). 자는 동안 `mach_absolute_time`이 멈추는 것도 게스트가 똑같이 본다 [추론].

### 4. Linux 호스트

- **호스트의 시간 페이지를 그대로 쓴다.** `pass.calls`가 이미 시계 0, 1, 5, 6의 호출을 호스트 커널에 넘기므로, 호스트 vDSO의 함수를 불러도 같은 시계다. 호스트 커널이 답과 vDSO의 답 사이의 순서를 지킨다.
- **방법.** 게스트 프로세스가 호스트의 `[vvar]`부터 `[vdso]`까지를 호스트 몫 페이지의 끝으로 옮긴다(`mremap`). 게스트의 vDSO는 그 바로 뒤에 있고, 함수까지의 거리는 모든 프로세스에서 같다. 커널의 vvar 페이지에 그 거리를 적는다.
- **봉인한 호스트.** 호스트 커널이 이 매핑을 봉인하면(`CONFIG_MSEAL_SYSTEM_MAPPINGS`) 옮기지도 떼지도 못한다. 그런 호스트에서는 시간만이 아니라 게스트 프로세스가 아예 시작하지 못한다. 프로세스가 처음에 호스트 몫 밖의 주소를 모두 비우기 때문이고, 이 방법이 생기기 전에도 같았다. fork한 프로세스는 만든 쪽과 같은 주소를 가져야 하는데 봉인된 자리는 프로세스마다 다르므로, 그 자리를 비켜 가려면 주소 무작위화를 끄고 게스트 커널이 그 구간을 모든 프로그램에서 빼 두어야 한다. 이 설정은 `CONFIG_CHECKPOINT_RESTORE`가 꺼져야 켜지고(6.18 `security/Kconfig`), 그 도움말은 gVisor와 rr도 깨진다고 적는다. Android의 `gki_defconfig`는 켠다. 데스크톱 배포판의 설정은 확인하지 않았다. GitHub의 Linux 러너가 봉인한다고 본 적이 있으나 틀렸다. 그때의 `EPERM`은 주소 0부터 매핑해 `vm.mmap_min_addr`에 걸린 것이었다.
- **거친 시계.** 게스트 커널의 페이지는 게스트의 프로세서가 모두 쉬면 오래될 수 있어, 거친 시계와 `time`도 호스트의 함수로 읽는다.
- **time namespace 안.** 단조 시계가 호스트와 다르다. vDSO는 호스트의 함수가 답한 시각에 그 이름공간의 vvar 페이지에 있는 오프셋을 더한다. 호스트의 함수는 스스로 시스템 콜을 부를 수 있고 그 호출은 게스트 커널로 온다. 게스트 커널은 호스트 몫 페이지에서 온 호출에는 오프셋 없는 시각을 답하므로 두 번 더해지지 않는다.
- **time namespace와 futex.** 기다리는 줄은 호스트 커널에 하나다. 이름공간의 시각으로 끝나는 기다림(`FUTEX_WAIT_BITSET`의 단조 시계, `futex_waitv`와 `futex_wait`의 시계 1)만 게스트 커널로 온다. 깨우기, 얼마 동안의 기다림, 벽시계까지의 기다림은 그대로 호스트가 받는다. 게스트 커널은 시각을 호스트의 것으로 바꾸고(`timens_ktime_to_host`) 그 스레드가 호스트에서 기다리게 한다. 그래서 이름공간 안과 밖이 같은 줄에 선다. 디버거나 프로그램의 seccomp 필터 때문에 게스트 커널로 온 futex 호출도 같은 길로 호스트의 줄에 선다. 그전에는 그런 호출이 게스트 커널의 줄에 섰으므로, 같은 단어를 기다리는 다른 스레드의 깨우기가 닿지 않았다(코드로 확인, 재현하지 않음).

### 5. 어디서나

- vvar 페이지는 커널의 데이터 한 장이고 모든 프로세스가 같은 장을 읽기 전용으로 붙인다. time namespace마다 한 장이 더 있다(업스트림과 같다). 커널의 timekeeping이 쓰므로 새 타이머는 없다.
- 페이지에는 업스트림의 내용과 회차, 폭, 호스트 함수까지의 거리만 있다. 거리는 같은 프로세스 안의 두 주소의 차이이고 주소가 아니다.
- `getcpu`는 시스템 콜이다. 호스트가 스레드를 옮길 때 알려 주지 않으므로 안에서 답하려면 옮길 때마다 프로세서에 적어야 하고, 그 값은 묻지 않는 스레드도 낸다.

**완성된 vDSO의 첫 값.** CI의 Windows x64 러너(실행 51299115424, 작업 158470778002, 코드 ea6d60fdf)에서 `clock_gettime` 한 번이 시스템 콜로 60,088 ns, vDSO로 429 ns였다. 카운터로 읽었다는 뜻이다. 러너가 가상 머신이라 시스템 콜은 개인 컴퓨터보다 비싸다.

**확인하지 못한 것.** 개인 컴퓨터에서 vDSO 한 번의 실제 시간, HVF와 Linux 호스트에서의 동작, 실제 절전과 최대 절전, 컨테이너 안에서 절전 알림이 오는지, AMD와 다른 Intel에서 프로세서끼리의 차이. `init.S`가 찍는 두 줄(시스템 콜과 vDSO)로 CI가 계속 잰다.

## R154. 게스트가 디스크에 쓴 것과 디스크에서 읽은 것이 다른 자리에 놓인 원인: 커널 메모리의 시작 주소 (2026-12-23)

**질문.** Windows에서 Ubuntu의 첫 부팅이 새 디스크에 `mke2fs`를 돌리고 바로 마운트하면, 세 번 가운데 두 번 `ext4_check_descriptors: Checksum for group ... failed`로 실패했다. 무엇이 디스크의 내용을 바꾸는가.

**기준과 방법.** 커널은 `5bdf44a6fa30`(android17-6.18-2026-12), 우리 코드는 `develop`의 1e8f0000c다. DSX의 실행 51257314923(성공), 51266490024의 첫 시도와 둘째 시도(실패)의 로그를 읽고, 로그의 체크섬 두 값으로 계산했다. 소스는 `block/fops.c`, `block/bdev.c`, `fs/iomap/buffered-io.c`, `fs/buffer.c`, `include/linux/buffer_head.h`, `fs/ext4/inode.c`, `fs/ext4/page-io.c`와 `dsx/memory`, `dsx/kernel`이다.

**답.** 커널의 물리 메모리가 시작하는 주소가 64 KiB의 배수일 뿐이었다. 리눅스는 그 주소가 가장 큰 페이지 묶음(여기서는 32 MiB)의 배수라고 믿는다. 그래서 128 KiB 이상의 묶음으로 쓰거나 읽은 것이 묶음 안에서 밀린 자리에 놓였다.

### 증거

그룹 설명자의 체크섬은 crc32c(그룹 번호, 설명자)의 아래 16비트다. 실패한 줄의 두 값은 같은 설명자 바이트로 계산되므로, 둘의 XOR은 그룹 번호의 차이만으로 정해진다. 8192개 그룹 가운데 맞는 것은 실패마다 하나뿐이다.

| 실행 | 실패한 그룹 | 두 값(계산, 저장) | 그 자리에 있던 설명자 | 거리 |
| --- | --- | --- | --- | --- |
| 51266490024, 첫 시도 | 1984 (블록 32) | 32213, 45991 | 그룹 3008 (블록 48) | 64 KiB |
| 51266490024, 둘째 시도 | 4032 (블록 64) | 43826, 14294 | 그룹 6080 (블록 96) | 128 KiB |

블록 32는 128 KiB 묶음의, 블록 64는 256 KiB 묶음의 첫 블록이다. 64 KiB와 128 KiB는 각각 그 묶음의 절반이다. 시작 주소가 고르게 정해진다면 이 표가 온전할 확률은 1/4, 블록 32에서 처음 깨질 확률은 1/2, 블록 64에서 처음 깨질 확률은 1/4이다. 세 번의 부팅이 한 번씩이었다.

### 경로

1. `mke2fs`가 표 512 KiB를 한 번에 쓴다. 블록 장치의 페이지 캐시는 이것을 자리에 맞는 큰 묶음(folio, 최대 2 MiB)에 담는다. 담는 자리는 묶음 안의 오프셋이라 옳다.
2. 디스크로 보낼 때 `submit_bh_wbc()`가 `bh_offset()`을 쓴다. 이것은 버퍼의 주소를 묶음의 크기로 나눈 나머지다. 묶음이 자기 크기의 배수인 주소에서 시작할 때만 옳다.
3. 페이지 할당기는 묶음을 페이지 번호로 정렬한다. 번호 0의 주소가 `VirtualAlloc2`가 준 64 KiB의 배수이므로, 더 큰 묶음의 주소는 크기의 배수가 아닐 수 있다. 그러면 묶음의 내용이 (시작 주소를 묶음 크기로 나눈 나머지)만큼 돌아간 채로 쓰인다.

**읽기도 같다.** ext4는 묶음의 블록이 디스크에서 이어져 있지 않으면 `block_read_full_folio()`로 돌아가고(`fs/ext4/readpage.c`의 `confused`), 이것도 `submit_bh()`로 읽는다. 그러면 옳은 블록이 묶음의 다른 자리에 놓인다. 디스크의 내용은 멀쩡하다. 이어진 블록은 묶음의 오프셋으로 읽으므로 괜찮다.

이것은 다른 증상으로 확인됐다. 새 구조의 Android 16에서 `PermissionController.apk`의 `resources.arsc`를 읽지 못하던 오류다. B8의 이미지를 맡은 쪽이 그 파일에서 디스크의 끊긴 곳에 걸친 128 KiB 묶음 11개의 앞뒤 절반을 바꾸어, 실패한 실행의 CRC(b8934ba4)를 그대로 얻었다. 그 계산은 그쪽의 결과이고 여기서 다시 하지 않았다.

### 언제부터

처음부터 있던 결함이다. bdfeef771(#1523, 2026-12-14)이 정렬을 요구하지 않고 커널의 메모리를 잡았고, 94cd2ef3f(2026-12-19)가 만든 64 KiB 조각의 풀도 같았다. 디스크 파일에 닿게 된 것은 ca9ee73e3(#1722, 2026-12-16)이 쓸 수 있는 디스크를 더하면서다. 두 실행 사이에 들어온 18652c87d는 원인이 아니다. 앞의 성공은 시작 주소가 우연히 맞은 것이다. Android에서는 위의 읽기 오류로 드러났지만 다른 결함으로 보였다.

Linux 호스트도 4 KiB만 보장한다. 6.7부터의 Linux는 큰 익명 매핑을 2 MiB에 맞춰 주므로 페이지 캐시의 묶음은 우연히 맞았을 것이다 [추론]. macOS는 16 KiB만 보장한다.

### 고침

- 커널 이미지가 ELF 노트로 `PAGE_SIZE << MAX_PAGE_ORDER`를 말하고, 호스트는 그 값의 배수에 메모리를 잡는다(`Image::block`, `Pool::for_kernel`). 값은 커널의 상수 하나에서 오므로 설정이 바뀌어도 따라간다.
- 메모리는 더 들지 않는다. Windows는 `VirtualAlloc2`의 주소 조건(`MEM_ADDRESS_REQUIREMENTS`)을 쓰고, Linux와 macOS는 주소를 한 묶음만큼 더 잡았다가 앞뒤를 돌려준다.
- 커널은 시작 주소가 그 배수가 아니면 첫 줄 뒤에 이유를 말하고 멈춘다.
- 노트가 없는 이미지, 곧 이 고침 전에 만든 커널은 호스트가 이유를 말하고 시작하지 않는다.

### 모든 범위

커널의 주소와 페이지 번호의 관계는 하나뿐이다: 주소 = 시작 주소 + 번호 x 4 KiB(`asm/page.h`). 그래서 시작 주소가 맞으면 모든 범위에서 맞는다.

| 범위 | 큰 묶음이 있는가 | 무엇이 맞게 하는가 |
| --- | --- | --- |
| 물리 메모리 | 있다. 최대 32 MiB | 시작 주소 |
| 커널 이미지 | 자리에는 없다. 시작 뒤 놓인 초기화 페이지는 할당기로 간다 | 번호 0에서 시작하므로 위와 같다 |
| 호스트 파일의 페이지(`fs/places.c`) | 없다. 한 페이지씩인 장치 페이지다 | 풀 바로 뒤라 같은 식이다 |
| 프로세스 자신의 메모리에 있는 페이지(`mm/own.c`) | 있다 | 번호와 커널 주소는 그대로이고 바이트만 다른 곳에 있다. 익명 페이지라 버퍼가 없다 |
| 호스트 프로그램에 빌려준 메모리(B8의 `dsx/kernel/lent`) | 없다. 64 KiB 조각씩이다 | 풀의 번호와 자리를 그대로 쓴다 |

B8의 두 브랜치(`feat/b8-delete-vm`, `feat/b8-macos-boot`)는 시작 주소를 정하는 코드를 바꾸지 않으므로 같은 결함이 있다.

같은 가정을 하는 다른 코드: `bh_offset()`은 ext4의 파일 쓰기(`fs/ext4/page-io.c`)도 쓰고, 2의 거듭제곱 크기의 `kmalloc`은 자기 크기의 배수인 주소를 약속한다. 주소를 묶음의 크기로 자르는 코드는 시작 주소가 맞으면 모두 옳다. 다른 까닭으로 틀린 곳은 읽은 범위에서 찾지 못했다. 커널 전체를 다 읽은 것은 아니다.

### 무엇이 잘못 쓰이거나 읽혔을 수 있는가

출시한 판에는 이 코드가 없다. `develop`을 새 구조로 돌린 개발자의 디스크만 해당한다.

- **`/data`의 보통 파일은 직접 해당하지 않는다.** ext4는 파일 시스템에 `encrypt`나 `verity` 기능이 있으면 큰 묶음을 쓰지 않는다(`ext4_should_enable_large_folio`). `/data`는 `fileencryption`으로 마운트하고 그 전에 `encrypt`가 켜진다. 파일의 내용을 호스트 파일에 두는 `/data`(`fs/data.c`)도 이 경로를 쓰지 않는다.
- **`encrypt`와 `verity`가 없는 ext4의 파일은 읽기부터 틀린다.** 위의 APK가 든 APEX가 그렇다. 틀리게 읽은 바이트로 앱이나 시스템이 만든 것(추출한 라이브러리, 컴파일한 코드, 캐시, 복사본)은 틀린 채로 `/data`에 남을 수 있다 [추론]. 이것은 파일 시스템의 체크섬에 걸리지 않는다. 블록이 끊긴 파일을 고쳐 쓰면 틀리게 읽은 것이 디스크로 간다.
- **블록 장치에 직접 쓴 것은 해당한다.** 첫 부팅에 `data_template.rs`가 1 MiB씩 쓰는 ext4의 틀, `fs_mgr`의 `mke2fs`, `tune2fs`와 `e2fsck`가 한 번에 64 KiB보다 많이 쓴 것이다. 틀의 그룹 설명자가 밀렸다면 마운트가 실패해 바로 드러난다. 아이노드 표, 비트맵, 저널이 밀렸다면 나중에 체크섬 오류로 드러난다.
- **마운트한 ext4의 메타데이터도 해당할 수 있다** [추론]. 미리 읽기가 블록 장치의 캐시에 큰 묶음을 만든 뒤에 ext4가 그 묶음의 버퍼로 쓰는 경우다. 로그로 본 적은 없다.
- **Ubuntu의 디스크**는 두 기능이 없으므로 파일의 내용이 읽기와 쓰기 모두 해당한다.

고침은 이미 잘못 쓰인 것을 되돌리지 않는다. `e2fsck -fn`은 메타데이터만 보고 파일의 내용은 보지 않으므로, 고치기 전의 새 구조로 쓴 디스크는 새로 만드는 것이 확실하다.

### 시험

- `dsx/memory/tests/pool_place.rs`: 풀 16개가 모두 32 MiB의 배수에서 시작하고, 새 풀에 확정된 메모리가 없다.
- `dsx/kernel/tests/start.rs`: 이미지가 말한 배수에서 메모리가 시작하고, 말하지 않은 이미지는 거절된다.
- `.github/scripts/kernel/astray.sh`: 이미지의 노트를 64 KiB로 바꾸어 잘못된 자리에서 시작시키고, 커널이 거절하는지 본다.
- `tests/init.S`, `tests/init_arm64.S`의 30번: 암호화하지 않은 디스크에 128 KiB부터 2 MiB까지를 한 번에 하나씩 쓰고 호스트의 파일에서 제자리를 확인한다. `disk-words.sh`가 호스트에서 한 번 더 본다. Windows에서 고치기 전의 시작 주소로 이 시험이 우연히 통과할 확률은 1/32이고, 이제는 커널이 그 전에 멈춘다.

**확인하지 못한 것.** 이 절을 쓸 때 위의 시험은 아직 CI에서 돌지 않았다. macOS의 시작 주소, Linux의 2 MiB 정렬, 개발자의 실제 디스크는 재지 않았다.

## R155. 새 구조의 Android 17을 실제 Windows PC에서 서비스로 부팅하기 (2026-12-23)

**결론.** Windows 서비스가 띄운 커널 프로세스에서 Android 17이 `sys.boot_completed=1`까지 부팅하고 설정 앱의 첫 화면이 나온다. 그전에는 커널 프로세스가 시작하지 못했다. 원인은 데스크톱 이름이었다. 부팅 시간과 메모리는 아직 목표와 멀고, 원인을 찾는 중이다.

**환경.** Galaxy Book4 Ultra(NT960XGP), Windows 11 Pro 10.0.26300, x86_64. 이미지는 Android 17, 첫 부팅(빈 `/data`)이다. 브랜치는 `feat/b8-boot-proof`(845b85b6f)와 `feat/b8-share-by-handle`(3b83127d6)이고, 둘 다 `develop`에 없다.

### 커널 프로세스가 시작하지 못한 원인

- **증상:** `dsa-kernel.exe`가 종료 코드 3221225794(`STATUS_DLL_INIT_FAILED`)로 바로 끝났다.
- **원인:** 서비스는 세션 0에서 사용자의 토큰으로 커널을 띄운다(1e28ca83f). 4d313c2af가 데스크톱으로 `winsta0\default`를 지정했는데, 이 이름은 프로세스가 도는 세션에서 찾는다. 세션 0의 그 데스크톱은 사용자가 열 수 없어 `user32.dll`의 초기화가 실패한다.
- **고침:** 데스크톱 이름을 빈 문자열로 둔다. 그러면 Windows가 그 사용자가 열 수 있는 창 스테이션을 만들어 준다(845b85b6f).

| 데스크톱 이름(SYSTEM 계정에서 띄운 재현 시험) | 결과 |
| --- | --- |
| `winsta0\default` | 3221225794로 실패 |
| 빈 문자열 | 정상 |
| 전용 데스크톱을 만들어 지정 | 정상 |

셋 가운데 새로 만들고 지울 것이 없는 빈 문자열을 골랐다.

### 두 번의 부팅

| 값 | 첫 번째(845b85b6f) | 두 번째(3b83127d6) |
| --- | --- | --- |
| 커널의 시험용 옵션(`CONFIG_HOSTED_TEST_MAPPED_APK`) | 켬 | 끔 |
| 호스트의 `settle-dump` | 켬 | 끔 |
| 공유 폴더 | 뺌 | 음악 폴더 하나 |
| SurfaceFlinger의 "Boot is finished" | 153.7초 | 231.0초 |
| init이 적은 `apexd`의 실행 시간 | 172.7초 | 267.3초 |
| `dsa-kernel`이 그때까지 쓴 CPU 시간 | 395초 | 451초 |
| `dsa-kernel`의 작업 집합 / 전용 메모리 | 2506 / 168 MB | 2401 / 170 MB |

2026-12-16의 첫 부팅은 87초였다(R134). 두 번째 부팅에서는 메모리를 약 8초마다 재는 도구가 함께 돌았고, 같은 PC에서 다른 컴파일 검사가 돌았을 수 있으므로 두 번의 차이를 코드의 차이로 읽지 않는다. 시험용 옵션과 `settle-dump`를 끄고도 빨라지지 않았으므로 이 둘은 느린 부팅의 주된 원인이 아니다.

정지 직전 `dsa-kernel`의 작업 집합은 다음과 같다.

| 무엇의 페이지인가 | 작업 집합 | 매핑한 뷰의 수 |
| --- | --- | --- |
| 공유 메모리(페이지 파일) | 1510.7 MiB | 164,532 |
| 시스템 이미지 파일 | 855.1 MiB | 20,720 |
| 프로세스 자신의 메모리 | 148.3 MiB | 79 |

부팅이 끝난 직후 게스트의 `/proc/meminfo`는 `Cached` 371 MB, `AnonPages` 289 MB, `Slab` 103 MB였다. 공유 메모리 1.5 GiB 가운데 게스트가 쓰는 것과 놓았지만 돌아오지 않은 것을 아직 나누지 못했다.

### 공유 폴더

커널이 사용자의 폴더를 열 수 있게 하려고 8f83d81fa는 폴더와 그 안의 파일마다 접근 권한(ACL)을 고쳐 썼다. 두 번째 부팅의 브랜치는 서비스가 파일을 열어 핸들을 커널에 넘긴다. 사용자의 폴더에는 아무것도 쓰지 않는다. 문서, 다운로드, 사진, 음악, 동영상 폴더 안의 모든 항목의 접근 권한을 부팅 전후로 비교했고 다른 것이 없었다. 음악 폴더는 `/data/media/0/Host/Music`에 마운트됐다. 그 안의 파일을 앱에서 읽고 쓰는 것은 확인하지 않았다.

**확인하지 못한 것.** 두 번째 이후의 부팅, 쉬는 상태의 메모리, 소리와 창의 동작은 재거나 보지 않았다. Android 16은 PC에서 부팅하지 않았다.

## R156. 새 구조의 첫 부팅이 느린 원인과 부팅 직후 메모리 (2026-12-23)

**결론.** 첫 부팅 184초 가운데 80초는 이미지를 만들 때 끝낼 수 있는 두 단계였다. 부팅 직후 메모리는 그래픽과 디스크 파일을 빼고 2,028 MiB에서 1,510 MiB로 줄었다. 아직 목표와 멀다.

**환경.** PC와 Windows는 R155와 같다. 이미지는 Android 17(17.0.0-16373615-9), 빈 `/data`의 첫 부팅이다. 호스트는 `feat/b8-memory-back` 0b6a4ad15를 `settle-dump`로 빌드했고, 커널은 9a85c1d84의 것이다. Active에서 한 번만 쟀다. 비교 값은 R155의 두 번째 부팅(3b83127d6)이고, 그때는 약 8초마다 재는 도구가 함께 돌았다. 그래서 줄어든 시간을 모두 코드의 효과로 읽지 않는다.

### 메모리

| 값(Active, 앱을 열기 전) | 전 | 후 |
| --- | --- | --- |
| 호스트 전체, 그래픽과 디스크 파일 제외 | 2,028 MiB | 1,510 MiB |
| 그중 전용 작업 집합 | 596 MiB | 460 MiB |
| 호스트 전체, 그래픽만 제외 | 3,121 MiB | 1,768 MiB |
| `dsa-kernel`의 작업 집합 / 전용 | 2,401 / 170 MB | 1,183 / 167 MB |

- **빈 메모리의 기록:** 커널은 4 KiB마다 64바이트의 기록을 둔다. 빈 메모리의 기록을 풀의 뷰에서만 버려, 두 번째 뷰가 붙잡고 있었다(만든 커밋 1c44a1a8e, 고친 커밋 775c16bfd).
- **읽은 이미지의 페이지:** 커널이 읽은 뒤에도 작업 집합에 남았다(만든 커밋 24c4ce324, 고친 커밋 9a85c1d84). 호스트의 파일 캐시에 있는 깨끗한 페이지라 Windows가 필요하면 가져가므로, 이것이 줄어든 양은 RAM이 늘어난 양이 아니다.

### 첫 부팅의 시간

"Boot is finished"는 231.0초에서 164.7초, Active까지는 278초에서 217초가 됐다. 164.7초는 SurfaceFlinger가 센 값이고, 커널의 시작부터는 184초다.

| 구간(초) | 길이 | 하는 일 |
| --- | --- | --- |
| 0~17.6 | 17.6 | init부터 zygote의 시작까지 |
| 17.6~25.7 | 8.1 | zygote의 미리 읽기 |
| 25.7~29.9 | 4.2 | system_server가 PackageManager에 이르기까지 |
| 29.9~71.8 | 41.9 | `cppreopts`: `system_b`의 odex와 vdex 135개를 `/data`로 복사 |
| 71.8~87.3 | 15.5 | 패키지 훑기, 주로 인증서 읽기 |
| 87.3~125.7 | 38.4 | APEX 안의 APK 24개를 `dex2oat`로 확인 |
| 125.7~149.7 | 24.0 | 서비스 시작 |
| 149.7~163.9 | 14.2 | 사용자 시작 |
| 163.9~174.3 | 10.4 | 화면 전체 캡처가 끝나기를 홈이 기다림 |
| 174.3~184.0 | 9.7 | Provision, 에이전트의 홈, 부팅 애니메이션의 끝 |

- **`cppreopts`:** 이미지가 배포된 빌드의 SYSTEM_OTHER를 비우지 않아 처음부터 있었다. 17099b874는 코드와 README에 게스트에 `system_other`가 없다고 적었는데 틀린 말이었다.
- **`dex2oat`:** 17099b874가 "ART는 APEX 안의 APK 옆에 있는 odex를 받지 않는다"는 이유로 이 앱들을 뺐다. ART는 `/system/framework/oat/<isa>/`에서 찾는다(Android 16과 17의 `DexLocationToOdexFilename`).
- **화면 캡처:** 에이전트가 부팅 중에 언어를 호스트의 언어로 바꾸면 화면의 설정이 바뀌어 WindowManager가 전체 화면을 찍는다. 그 그림을 읽을 때 드라이버가 준 메모리를 4 KiB씩 붙였다(c80b42f8f). 그림 한 장에 약 33,000번이라는 수는 코드와 크기로 계산한 값이고 재지 않았다.

**결정.** 앞의 두 단계는 이미지를 만들 때 끝낸다(`feat/first-boot-odex`). 캡처는 붙이는 단위를 2 MiB로 키우고, Android를 처음부터 호스트의 언어로 켜서 설정이 바뀌지 않게 하는 방법을 확인한다.

**확인하지 못한 것.** 세 수정의 효과는 재지 않았다. 두 번째 이후의 부팅과 쉬는 상태의 메모리도 재지 않았다.

## R157. 게스트의 GPU 요청(ioctl)이 호스트가 모르는 페이지를 만날 때 (2026-12-23)

질문: Linux 호스트에서 렌더 노드의 요청은 게스트 커널이 허락한 뒤 호스트 커널이 바로 처리한다. 그때 호스트의 드라이버가 만지는 페이지를 게스트 커널이 아직 주지 않았으면 요청이 `EFAULT`로 실패한다. 실제 Linux라면 실패하지 않는 요청이다. 요청을 한 번만 하면서 이 페이지를 어떻게 가져올 것인가.

**제안.** 호스트 커널이 자기 폴트를 알려 주는 `userfaultfd`를 쓰고, 주소로 준 메모리(userptr)는 게스트 커널이 먼저 가져와 고정하며, NVIDIA 노드는 요청의 표로 한다. 특권 프로그램이 `/dev/userfaultfd`를 열어 주어야 하고, 이것은 소유자가 정한다(PROJECT Q37). 결정된 것은 없다. 구현은 없다. Android의 부팅에는 렌더 노드가 필요 없다.

**방법.** 소스와 문서를 읽었다. 어떤 컴퓨터에서도 시험하지 않았다.

- Linux 6.18이 기준이다. `mm/hmm.c`는 7.0, 7.1, 7.2, 7.3과 7.4 개발판도 보았고, 필요한 기능이 언제 생겼는지는 5.10에서 6.12까지의 소스에서 찾았다.
- NVIDIA open-gpu-kernel-modules 620.85.02, gVisor의 nvproxy(`master`), Fedora의 selinux-policy(`rawhide`), 배포판의 커널 설정을 2026-12-23에 읽었다.

### 1. 드라이버가 만나는 세 경우

| 경우 | 호스트에 있는 것 |
| --- | --- |
| 아무도 만지지 않은 페이지 | 매핑이 없다 |
| 게스트 커널이 쓰이는지 보려고 세워 둔 페이지 | 접근이 없는 매핑 |
| `fork` 뒤에 함께 쓰는 페이지에 쓰기 | 읽기 전용 매핑 |

macOS와 Windows에는 이 문제가 없다. 렌더 노드는 호스트 커널이 게스트의 호출을 처리하는 Linux에서만 보인다.

### 2. 방법의 비교

| 방법 | 얻는 것 | 비용과 빈틈 |
| --- | --- | --- |
| 1. `userfaultfd` | 요청의 모양을 몰라도 되고, 요청은 한 번이다. 드라이버는 페이지가 올 때까지 기다린다 | 특권 프로그램이 장치를 열어 주어야 한다. GPU를 연 프로세스는 자기 코드의 폴트도 이 길로 간다(스레드 전환 두 번쯤으로 본다. 재지 않았다). 아래 3의 빈틈이 있다 |
| 2. 요청마다 포인터의 자리를 적은 표 | 특권이 필요 없다 | 표는 커널의 버전마다 늘고 NVIDIA는 드라이버의 버전마다 바뀐다. 모르는 요청은 거절하거나 `EFAULT`를 남긴다. 드라이버가 요청 밖에서 나중에 다시 읽는 메모리는 막지 못한다 |
| 3. 요청 전에 모든 페이지를 채우기 | 단순하다 | 앱이 예약만 하고 만지지 않은 메모리가 모두 RAM이 된다. **메모리가 늘어나므로 버린다** |
| 4. 빈 자리에 FUSE 파일을 매핑 | 특권 없이 폴트가 사건이 된다 | 복사와 둘째 캐시가 생기고, 읽기 전용 페이지에 쓰는 경우를 풀지 못한다 |
| 실패한 요청을 다시 하기 | 가장 쉽다 | 드라이버가 일을 한 뒤 답을 쓰다가 실패했을 수 있다. 다시 하면 핸들이 새거나 일이 두 번 간다. 그래서 dbd52c832를 되돌렸다 |

gVisor의 nvproxy는 방법 2다. 아는 구조체만 복사해 넘기고, 모르는 할당 종류는 `EINVAL`로 거절하며, 드라이버의 버전마다 표를 둔다.

방법 1이 바꾸는 것은 GPU를 연 프로세스뿐이다. 빈 자리에는 메모리를 쓰지 않는 매핑을 등록하고, 세워 둔 페이지는 선반으로 옮기며, 함께 쓰는 페이지는 `userfaultfd`의 쓰기 보호로 매핑한다. 늘어나는 것은 호스트의 매핑 기록이고 페이지는 늘지 않는다.

### 3. 방법 1의 빈틈

- **amdgpu와 xe의 userptr:** `hmm_range_fault`로 페이지를 얻는데, 이 함수는 기다림을 허락하지 않아 `userfaultfd`가 오류를 돌려준다. 기다리는 함수(`hmm_range_fault_unlocked_timeout`)는 7.3에서 생겼다. xe가 페이지를 얻는 `drm_gpusvm_get_pages`는 7.3부터 이것을 쓰고, amdgpu는 7.4 개발판에서도 옛 함수를 쓴다.
- **NVIDIA의 userptr:** `os_lock_user_pages`가 `pin_user_pages`를 부르고, 6.18에서 이 호출도 기다림을 허락하지 않는다.
- **NVIDIA의 공유 메모리(UVM의 HMM):** `uvm_hmm_vma_is_valid`가 `userfaultfd`에 등록된 매핑을 모두 거절한다. 이미 있는 페이지도 마찬가지다. 그래서 등록하면 지금 되던 것이 안 될 수 있다. NVIDIA 노드를 연 프로세스에는 방법 1을 그대로 쓰지 않는다.
- **i915의 userptr:** `pin_user_pages_fast`를 쓰고 이 길은 기다린다.

주소로 준 메모리는 게스트 커널이 먼저 가져와 드라이버가 쓰는 동안 고정하면 된다. 고정한 페이지는 메모리가 모자라도 회수되지 않는다. 주소 공간 전체를 GPU와 함께 쓰는 방식(SVM)은 고정할 수 없다. 그래서 amdgpu(KFD)의 SVM과 7.3보다 오래된 커널의 xe SVM은 남는다.

### 4. 호스트가 갖춰야 하는 것

| 필요한 것 | 생긴 버전 |
| --- | --- |
| 함께 쓰는 메모리(shmem)의 쓰기 보호 | 5.19 |
| `/dev/userfaultfd` | 6.1 |
| arm64의 쓰기 보호 | 6.10 |

그래서 가장 오래된 커널은 **x86_64에서 6.1, arm64에서 6.10**이다.

| 배포판 | `CONFIG_USERFAULTFD` | `CONFIG_PTE_MARKER_UFFD_WP` |
| --- | --- | --- |
| Arch(x86_64) | 켜짐 | 켜짐 |
| Fedora rawhide(x86_64, arm64) | 켜짐 | 켜짐 |
| Debian(공통 설정) | 켜짐 | 적혀 있지 않다. 커널의 기본값은 켜짐이다 |
| Ubuntu(x86_64) | 켜짐 | 켜짐 |

Ubuntu의 값은 다른 사람이 옮겨 둔 사본(`andersrh/kernel-ubuntu-el`, gcc 15.2로 만든 설정)에서 읽었다. Ubuntu의 git 서버가 요청을 거절해(HTTP 421) 원본은 보지 못했다.

**특권.** 시스템 호출 `userfaultfd`로 커널의 폴트까지 받으려면 `CAP_SYS_PTRACE`나 `vm.unprivileged_userfaultfd=1`이 필요하고, 이 값의 기본은 0이다. `/dev/userfaultfd`는 파일의 권한만 본다. 장치에서 만든 것은 만든 프로세스의 메모리에 묶이므로, 특권 프로그램이 연 파일을 게스트 프로세스가 받아 스스로 만들면 된다. 우리 서비스의 유닛은 쓸 장치를 `DeviceAllow`로 하나씩 적으므로 한 줄이 더 필요하다.

**Fedora의 SELinux.** 장치의 라벨은 `userfaultfd_device_t`다. 정책은 제한 없는 도메인이 이 장치를 열고 `userfaultfd`를 만들고 쓰는 것을 허락한다. `/usr/lib/dsa/bin`의 라벨은 `bin_t`이고, systemd가 거기서 시작한 서비스는 제한 없는 `unconfined_service_t`가 된다고 읽었다. 그러면 정책을 더할 필요가 없다.

### 5. 확인하지 못한 것

- 어느 방법도 돌려 보지 않았다. 폴트 하나의 비용과, 이 `EFAULT`가 실제 프로그램에서 얼마나 자주 나는지 모른다.
- Ubuntu의 원본 설정, Ubuntu의 arm64 설정, Ubuntu의 지난 릴리스별 설정.
- Fedora에서 서비스가 실제로 어느 도메인에서 도는지.
- nouveau와 virtio의 드라이버, NVIDIA의 닫힌 사용자 라이브러리가 하는 요청.

## R158. 첫 부팅의 수정을 넣은 뒤 PC에서 다시 잰 값 (2026-12-23)

**결론.** Active까지 첫 부팅은 217초에서 91초로, 같은 `/data`로 다시 켜면 60초다. 두 번 모두 설정 앱의 창이 열렸다. 메모리는 줄지 않았다.

**환경.** PC와 Windows는 R155와 같다. 이미지는 Android 17(17.0.0-16373615-9)에 `feat/b8-boot-next` b33585ad1의 이미지 수정을 넣은 것이다. 커널과 호스트 프로그램은 3739249c5이고 호스트는 `settle-dump`로 빌드했다. 한 번씩만 쟀고, 첫 부팅에서만 Active 직후 메모리를 재는 도구를 한 번 돌렸다.

### 시간

| 값(초) | R156 | 이번 첫 부팅 | 두 번째 켜기 |
| --- | --- | --- | --- |
| 시작 명령부터 Active까지 | 217 | 91 | 60 |
| SurfaceFlinger의 "Boot is finished" | 164.7 | 53.4 | 38.8 |
| 커널의 시작부터 "Boot is finished"까지 | 184 | 약 74 | 재지 않음 |
| 설정 앱의 첫 화면 | 기록 없음 | 9.1 | 6.0 |

`cppreopts`의 복사와 APEX 앱의 `dex2oat`가 없어졌다. 남은 것은 다음과 같다.

- **화면 캡처 5.3초:** 4.9초가 4097x4097 버퍼 하나를 읽어 오는 일이다. dd66cf608(드라이버가 준 메모리를 2 MiB씩 붙임)이 이것을 줄였다고 할 근거는 없다. 같은 구간이 수정 전의 다른 부팅에서도 4.9초와 5.6초였다. 호스트가 읽는 시간과 게스트가 쓰는 시간 가운데 어느 쪽인지는 모른다.
- **첫 부팅 dexopt 2.3초:** 앱 105개를 모두 건너뛰고 컴파일은 하지 않는다. 이미지에 모두 들어 있는데 PackageManager가 앱마다 확인한다.
- **두 번째 켜기 60초:** 긴 기다림 하나가 아니라 여러 단계에 나뉘어 있다. 가장 긴 것은 system_server의 22.7초다.
- **설정 앱의 첫 화면:** system_server의 잠금을 기다린다(첫 부팅 3.5초, 두 번째 약 1.9초).

### 메모리

첫 줄은 앱 창 하나가 열린 때, 나머지는 Active 때 `processes-active.txt`의 값이다.

| 값 | R156의 부팅(9a85c1d84) | 이번 |
| --- | --- | --- |
| `dsa-hostd`의 합계, 그래픽과 디스크 파일 제외 | 1,527 MiB | 1,617 MiB |
| `dsa-kernel`의 작업 집합 | 1,183 MiB | 1,080 MiB |
| `dsa-kernel`의 전용 메모리 | 167 MiB | 170 MiB |
| 게스트 프로세스의 전용 메모리 합계 | 338 MiB(75개) | 345 MiB(76개) |
| `dsa-kernel`이 Active까지 쓴 CPU 시간 | 413초 | 120초 |

첫 줄은 여러 프로세스가 함께 쓰는 페이지를 프로세스마다 센다. 전용과 공유 한 번으로 세면 이번 값은 적어도 1,137 MiB다(커널의 전용 146, 그래픽을 뺀 커널의 공유 약 707, 게스트 프로세스 79개의 전용 283). 게스트 프로세스의 작업 집합에만 있는 페이지는 빠져 있어 하한이다. 앞 부팅은 이 방식으로 세지 않았다.

**결정.** 언어를 부팅 중에 바꾸지 않게 해 캡처의 원인을 없애고(`feat/first-language`), 첫 부팅의 dexopt 확인을 이미지가 보장하게 한다. APEX가 페이지 캐시에 한 번 더 올라가는 334 MiB는 `feat/b8-memory-back`이 호스트의 페이지를 그대로 쓰게 바꾸었고 시험을 기다린다.

**확인하지 못한 것.** 커널 프로세스가 부팅 동안 쓴 CPU 시간 약 120초와 게스트 프로세스의 페이지 폴트 약 107만 번을 어디에 썼는지, 쉬는 상태의 메모리, 창과 소리의 품질.

## R159. 설계대로 고친 커널을 PC에서 부팅한 값과, 쉬는 커널이 코어 하나를 계속 쓴 원인 (2026-12-23)

**결론.** APEX의 두 번째 사본을 없애고 CPU마다의 빈 페이지 목록을 제한한 커널(71890cbfc)은 메모리를 줄였지만 부팅이 느려졌다. 쉬는 동안에도 `dsa-kernel`이 코어 하나를 계속 쓴다. `arch/hosted/mm/own.c`의 `after_get()`이 자기 자신을 다시 예약해 끝없이 도는 것이 원인이다. d26f73de0(2026-12-19)부터 있었다.

**환경.** PC, Windows, Android 17 이미지는 R158과 같다. 한 번씩만 쟀다.

### 시간과 메모리

| 값 | R158(3739249c5) | 이번(71890cbfc) |
| --- | --- | --- |
| 첫 부팅, 시작 명령부터 Active까지 | 91초 | 215.5초 |
| 두 번째 켜기, Active까지 | 60초 | 112초 |
| 첫 부팅의 Active까지 `dsa-kernel`의 CPU 시간 | 120초 | 593초 |
| 설정 앱의 첫 화면(호스트의 창) | 9.1초, 6.0초 | 18.8초, 31.3초 |
| 첫 앱 뒤 `dsa-hostd`의 합계, 그래픽과 디스크 파일 제외 | 1,617 MiB | 1,356 MiB |

두 번째 켜기에서 앱을 연 뒤의 같은 합계는 1,196 MiB, 240초 쉰 뒤는 1,131 MiB다. 여러 프로세스가 함께 쓰는 페이지를 프로세스마다 세므로 실제보다 크다. 공유를 한 번만 센 값은 재지 않았다.

첫 부팅에서 `ANR in system`이, 두 번째에서 `com.android.externalstorage`의 시작 실패가 네 번 났다. 설정 앱의 창을 눌러도 입력이 앱에 닿지 않았고, 원인은 따로 찾는다.

### 쉬는 커널

같은 `/data`로 세 번째 켠 Android가 Dozing일 때 30초를 쟀다. `dsa-kernel`이 코어 하나의 104%, 게스트 프로세스 90개가 합쳐 8.8%를 썼다. 커널에서 바쁜 스레드는 "kernel processor 1" 하나였다.

그 스레드의 레지스터와 스택을 여덟 번 떠서 그 `vmlinux`의 심볼로 풀었다. 여덟 번 모두 `hosted_guest` 아래의 `task_work_run`이었고, 여섯 번은 `after_get`이나 그것이 부른 함수였다. 나머지 두 번은 `task_work_run` 자신과 그 사이의 타이머 인터럽트였다.

- `after_get()`은 게스트가 잠시 빌려준 페이지를 누가 아직 쥐고 있으면 `arm_after_get()`으로 자기를 다시 예약한다. 주석은 다음에 프로그램으로 돌아갈 때 다시 본다고 적었다.
- `task_work_run()`은 예약이 하나도 남지 않을 때까지 그 자리에서 되풀이한다. 그래서 다음 번이 아니라 같은 번에 계속 돌고, 그 스레드는 페이지가 놓일 때까지 프로그램으로 돌아가지 못한다.

**결정.** 같은 번에 다시 예약하지 않게 고치고, 쥐고 있는 페이지가 있어도 프로그램으로 돌아가는지 커널 자체 시험에 넣는다(`feat/b8-memory-back`).

**확인하지 못한 것.** 이 반복이 부팅이 느려진 원인의 전부인지. d26f73de0은 R158의 커널에도 있었으므로, 이번에 더 심해진 까닭이 따로 있다. 고친 커널로 다시 잰다.

## R160. 끝없는 반복과 느린 부팅을 고친 커널을 PC에서 다시 잰 값 (2026-12-23)

**결론.** 커널 7f24c4a6b(`feat/b8-memory-next-boot`)는 첫 부팅이 85.8초, 두 번째가 59.4초로 R158보다 느리지 않고, 쉬는 동안 코어 하나를 쓰던 반복이 없다. R159의 두 원인이 맞았다. 메모리는 목표(앱이 없을 때 100 MiB 미만)와 아직 멀다.

**환경.** PC, Windows, Android 17 이미지, 호스트 프로그램 모두 R159와 같고 커널만 다르다. 한 번씩만 쟀다. Active까지의 시간은 서비스의 로그 값이다.

**고친 것.**

- `after_get()`은 프로그램이 실제로 돈 뒤에 한 번만 다시 본다(24e62b825). 반복을 만든 커밋은 d26f73de0이다.
- 비어 있던 자리에 페이지를 처음 넣을 때는 프로세스 전체의 주소 변환을 비우지 않는다(7f24c4a6b). 부팅을 느리게 한 커밋은 a9e24e273(이 브랜치에서는 6af1e7d88)이고, 읽기 전용 파일의 첫 폴트마다 비우게 했다.

| 값 | R158(3739249c5) | R159(71890cbfc) | 이번(7f24c4a6b) |
| --- | --- | --- | --- |
| 첫 부팅, Active까지 | 91초 | 215.5초 | 85.8초 |
| 두 번째 켜기, Active까지 | 60초 | 111.4초 | 59.4초 |
| 첫 부팅의 Active까지 `dsa-kernel`의 CPU 시간 | 120초 | 593초 | 120초 |
| 설정 앱의 첫 화면(호스트의 창), 첫 번째와 두 번째 켜기 | 9.1초, 6.0초 | 18.8초, 31.3초 | 3.1초, 5.0초 |
| 로그의 ANR 줄 | 적지 않았다 | 9 | 0 |

**쉬는 CPU.** 두 번째 켜기에서 설정 앱의 창을 연 채 240초 쉰 뒤 20초를 쟀다. `dsa-kernel`이 코어 하나의 5.47%, 게스트 프로세스가 합쳐 약 3.3%, 창 관리자가 0.23%다. R159의 104%는 창 없이 Dozing일 때라 같은 상태가 아니다. 창 없이 쉬는 값은 다시 재야 하고, 남은 5.47%가 무엇인지도 찾아야 한다.

**카운터.** `nr_tlb_local_flush_all`은 첫 앱 뒤 994, 두 번째 켜기의 앱 뒤 711, 쉰 뒤 1,003이다. 앞 커널에는 이 카운터가 없어 전후를 비교하지 못한다.

**메모리.** 같은 때(창 하나를 연 채 쉰 뒤)의 값이다.

| 값 | R159의 커널 | 이번 |
| --- | --- | --- |
| 모든 DSA 프로그램의 전용 작업 집합 | 527 MiB | 469 MiB |
| 커널 프로세스의 작업 집합에 있는 공유 메모리 | 587 MiB | 594 MiB |
| `nr_slab_unreclaimable` | 25,619쪽(약 100 MiB) | 25,015쪽(약 98 MiB) |

둘을 더하면 약 1,060 MiB다. 커널 프로세스는 만지지 않고 다른 프로세스만 만진 공유 페이지는 여기에 들지 않는다. 작업 관리자는 전용만 보이고, 설정 앱은 공유를 프로세스마다 다시 더하므로 둘 다 이 값과 다르다. 공유 메모리를 커널의 기록으로 한 번만 세는 식을 만드는 중이다(`feat/network-status`).

**결정.** 두 수정을 `feat/b8-memory-back`에 둔다. 다음은 창 없이 쉬는 CPU를 재고, 469 MiB와 594 MiB가 무엇으로 이루어졌는지 나누는 일이다.

## R161. Linux 호스트에서 앱이 게스트 커널의 메모리에 닿는가 (2026-12-23)

질문: Linux 호스트에서는 게스트의 코드가 호스트 프로세스 안에서, 호스트의 쪽 옆에서 바로 돈다(FR-49). 앱의 네이티브 코드가 게스트 커널의 메모리를 읽고 쓸 수 있는가. 그렇다면 무엇으로 막는가.

답: **닿는다. x86_64와 arm64가 같고, 막는 코드가 없다.** 앱 ↔ 앱, 앱 ↔ 시스템의 경계(FR-52의 첫 줄)가 Linux에서는 서지 않는다. 호스트와의 경계(컨테이너)는 그대로다. 막는 길은 gVisor의 systrap과 같은 모양으로 정했다: 게스트 스레드는 매핑을 할 수 없고, 매핑은 따로 둔 스레드 하나가 한다.

**방법.** develop 314df1c35의 코드와 gVisor의 소스(46cdbf600)를 읽었다. 돌려 본 것은 없다. "(추정)"을 붙인 비용은 재지 않은 값이다.

### 1. 세 길

| 길 | 어떻게 | 코드 |
| --- | --- | --- |
| A. 호스트 코드로 뛰기 | 필터는 콜을 낸 주소만 본다. 주소가 `[host]` 안(시계의 쪽은 뺀다)이면 번호와 인자를 보지 않고 허락한다. 호스트 프로그램의 코드는 게스트의 주소 공간에 실행할 수 있게 매핑되어 있고, 번호와 인자 여섯을 레지스터에서 받는 콜 명령이 그 안에 있다. 앱이 거기로 뛰어 풀의 설명자로 `mmap`을 부르면 게스트 커널의 메모리를 읽고 쓴다 | `dsx/syscall/pass.linux.rs`의 `allow_host_code()`(`filter()`와 `narrowing()`이 쓴다), `trap.linuxX64.rs`와 `trap.linuxArm64.rs`의 `raw()`, `open_call.linuxX64.rs`와 `open_call.linuxArm64.rs` |
| B. 변경 큐에 쓰기 | 주소 공간의 변경 큐가 호스트의 쪽에 읽기와 쓰기로 매핑되어 있다. 앱이 `Change::Map` 하나를 써넣고 아무 콜이나 부르면 처리기가 그대로 적용한다. 검사는 쪽 단위인지와 풀 안인지뿐이다. 뛸 필요도 없다 | `dsx/memory/changes.rs`의 `Changes::map()`, `space.rs`의 `Change::valid()`, `space.linux.rs`의 `apply()`와 `put()` |
| C. 풀 없이 컨테이너의 허용 목록으로 | 커널 프로세스와 게스트 프로세스가 seccomp 허용 목록 하나를 함께 쓴다. 거기에 `openat`, `socket`, `connect`, `process_vm_writev`, `pidfd_getfd`가 있다. A처럼 뛰면 컨테이너가 들인 폴더의 파일을 SELinux 검사 없이 연다. 그래서 풀만 막아서는 모자란다 | `dsx/process/contain.linux.rs`의 허용 목록 |

- **`[host]`의 자리는 비밀이 아니다.** `/proc/self/maps`에 이름이 있고 `AT_SYSINFO_EHDR`이 그 안을 가리킨다.
- **프로세스가 평생 쥔 설명자:** 풀(`PoolFile`, 읽기와 쓰기), 소켓 셋(트랩, 제어, 파일), 제어 채널, 벨, 오류 출력.
- **콜 없이 바로 읽고 쓰는 것:** 처리기의 스택과 그 앞의 상태, 호스트 스레드들의 스택, 힙(주소 공간, 파일, 스레드의 장부), 채널, 변경 큐, 선반과 임시 자리. 넘긴 설명자의 표는 읽기만 된다.
- **앱 자신의 seccomp 필터도 비켜 간다.** 좁히는 필터(`narrowing()`)도 호스트의 쪽에서 낸 콜은 허락한다.
- **arm64**에는 스레드마다 쓰기와 실행을 번갈아 켜는 쪽이 하나 더 있다(한 명령씩 돌리는 자리, `fill_slot()`).

### 2. 언제부터

처음부터 있던 결함이다. 되던 것이 깨진 것이 아니다.

- 4f76c6b32(2026-12-19, PR 1836)가 주소만 보는 필터를 넣었다. `dsx/syscall/pass.rs`의 "What the host itself must hold"는 앱이 처리기로 뛰어 아무 콜이나 낼 수 있다고 적고, 호스트가 그 프로세스에 게스트 커널이 넘긴 것 말고는 주지 않으므로 괜찮다고 했다.
- 0e44b2e8b(2026-12-20, PR 1858)가 변경 큐를 읽기와 쓰기로 매핑했다.
- 14ace940a(2026-12-20, PR 1862)가 게스트 프로세스마다 풀의 설명자를 주었다(`dsx/process/kernel.linux.rs`의 `Guest::start()`). 이때 위의 전제가 틀린 것이 되었고, 결함이 실제가 되었다.
- 이것을 담은 릴리스는 없다. 세 커밋은 어떤 태그에도, `preview`, `release`, `main`에도 없다.

### 3. 막는 길

| 길 | 막는 것 | 비용 | 호스트에 바라는 것 |
| --- | --- | --- | --- |
| 가. 게스트 프로세스마다 KVM 격리 칸 | A, B, C 모두. 호스트의 쪽이 앱의 주소 공간에 없다 | 콜: SIGSYS와 `sigreturn` 대신 KVM에서 한 번 나온다. 가상 머신이 아닌 컴퓨터에서는 비슷하다(추정). 지금 처리기도 거치지 않는 콜(`sched_yield`, `membarrier`, `madvise`, futex 깨우기)은 그 길을 잃는다. 폴트: `mmap` 대신 표를 고치므로 더 쌀 것이다(추정). 메모리: 프로세스마다 VM 구조체, 가상 프로세서, 페이지 표 두 벌. Windows의 격리 칸은 하나에 1.9~2.3 MiB였고(R135) KVM은 재지 않았다 | `/dev/kvm`. 가상 머신 안에서는 중첩 가상화. systemd의 기본 권한은 0666이지만 배포판마다 다를 수 있다 |
| 나. 게스트 스레드는 매핑을 못 하고, 매핑하는 스레드를 따로 둔다(gVisor systrap의 모양) | A, B, C. 5절의 두 가지를 함께 풀어야 한다 | 콜: 전환이 늘지 않고 필터의 검사만 는다. 폴트: 스레드 사이에 한 번 더 넘긴다, 약 3~10 µs(추정). 메모리: 프로세스마다 읽기 전용 쪽 하나쯤(추정). 장부는 커널 프로세스로 옮기고 두 벌을 두지 않는다 | Linux 5.9(`SECCOMP_IOCTL_NOTIF_ADDFD`), 한 번에 끝내는 꼴은 5.14. 하이퍼바이저는 필요 없다 |
| 다. `mmap`마다 커널 프로세스가 보고 "계속"으로 답한다 | 안전하지 않다. 설명서가 보안 판단에 쓰지 말라고 적는다 | 매핑하는 콜마다 왕복 하나 | Linux 5.5 |
| 라. 메모리 보호 키(PKU) | 막지 못한다 | 거의 없다 | x86의 PKU. 키는 16개다 |

- **라가 안 되는 까닭.** 권한을 바꾸는 `WRPKRU`는 특권 명령이 아니라서 네이티브 코드나 JIT가 만든 코드가 다시 연다. USENIX Security 2020의 "PKU Pitfalls"는 이런 격리를 커널을 거쳐서도 넘는다고 한다(초록만 읽었다).
- **가가 빠뜨리는 것.** 중첩 가상화가 없는 가상 머신, 그리고 Android 안의 Android다. 일반 앱은 VM을 쓸 수 없다(R147). GitHub의 arm64 러너에도 `/dev/kvm`이 없어(R141) CI로 시험할 수 없다.

### 4. gVisor가 하는 것

- **systrap도 스텁을 앱의 주소 공간에 둔다.** 스텁 프로세스는 설명자 표도 gVisor의 커널(Sentry)과 나눠 쓴다.
- **앱의 코드를 돌리는 스레드에는 필터가 하나 더 있다.** 스텁의 자리에서 내는 `futex`와 `rt_sigreturn`(x86_64는 `arch_prctl`도)만 되고 `mmap`은 되지 않는다.
- **매핑은 콜 스레드가 따로 한다.** 시킬 콜은 앱이 읽기만 하는 쪽으로 받고, 돌려주는 값은 앱이 고칠 수 있다고 보고 쓴다(`syscall_thread.go`).
- **프로세스 전체의 필터도 `mmap`의 인자를 본다**(`stubfilter/stubfilter.go`). 앱의 매핑은 공유이고 자리가 정해진 것, 사용자 주소의 끝 아래만 된다. 스텁의 자리에는 실행할 수 있는 매핑이 되지 않는다.
- **KVM 플랫폼**은 앱마다 페이지 표를 두고 Sentry를 앱이 닿지 못하는 곳에 둔다. gVisor의 안내는 가상 머신이 아닌 컴퓨터에는 KVM, 가상 머신 안에는 systrap을 권한다.

### 5. 결정: 나

통과(FR-49: 검사한 콜은 호스트 커널이 한다)를 그대로 두고, Android 안의 Android(FR-50)에서도 서는 길은 이것뿐이다. 가는 통과하는 콜마다 격리 칸에서 나오게 하고, `/dev/kvm`이 없는 호스트를 거절하게 한다. 16 KiB 호스트를 KVM 격리 칸으로 받을지는 R152의 물음으로 남는다.

- **게스트 스레드**의 필터는 주소가 아니라 번호와 인자를 본다. `pass.calls`의 콜과 처리기에 꼭 필요한 몇 가지만 되고, 설명자는 프로세스 자신의 것보다 아래만 된다. `mmap`, `mprotect`, `openat`, `socket`, `dup`, `process_vm_writev`는 되지 않는다.
- **매핑 스레드**는 지금 있는 첫 스레드다. 설명자 표를 따로 가져서 풀은 게스트 스레드의 표에 없다. 레지스터와 읽기 전용 쪽만 쓰고 앱이 쓸 수 있는 메모리를 만지지 않는다.
- **변경 큐와 장부**는 게스트 프로세스에서 나간다. 커널 프로세스가 쥐고 콜을 하나씩 시킨다.
- **넘기는 설명자**는 커널 프로세스가 `ADDFD`로 놓고, 권리가 끝나면 표시만 지우지 않고 닫는다.
- **새 스레드**는 자기 스택을 만지기 전에 레지스터만으로 필터를 건다.
- **이름 찾기와 프록시 찾기**는 게스트 프로세스에서 나간다. 지금은 제어 스레드가 앱이 쓸 수 있는 스택 위에서 하고, 넓은 콜이 필요하다. 어느 앱이 묻는지 호스트가 계속 볼 수 있어야 하므로(FR-28) 방법과 그것을 보이는 시험을 먼저 적는다.
- **`ioctl`**은 게스트 커널로 간다. 필터는 설명자마다 허락한 명령을 볼 수 없기 때문이다. GPU의 렌더 노드에서 꼭 필요하다고 잰 값이 보일 때만 그 설명자 하나에 정해진 명령 목록을 둔다.

앱의 메모리는 지금처럼 앱 프로세스의 것이다. 예약하는 것도, 두 벌로 두는 것도 없다.

**확인하지 못한 것.** 세 길을 실제로 돌려 보지 않았다. 고치기 전에 두 프로세서에서 게스트 프로그램이 하는 시험으로 만든다. 비용은 고치기 전과 뒤에 CI에서 잰다: 통과하는 읽기, 게스트 커널로 가는 콜, 쪽 폴트, 프로세스마다의 개인 메모리와 공유 메모리.

**출처.** [gVisor systrap](https://github.com/google/gvisor/tree/46cdbf6002d64722ff274cb583148eefb72f2a96/pkg/sentry/platform/systrap), [gVisor 플랫폼 안내](https://github.com/google/gvisor/blob/46cdbf6002d64722ff274cb583148eefb72f2a96/g3doc/architecture_guide/platforms.md), [pkeys(7)](https://man7.org/linux/man-pages/man7/pkeys.7.html), [seccomp_unotify(2)](https://man7.org/linux/man-pages/man2/seccomp_unotify.2.html), [PKU Pitfalls](https://www.usenix.org/conference/usenixsecurity20/presentation/connor).

## R162. Linux 호스트에서 Android 17이 처음 부팅했다 (2026-12-23)

### 환경

- CI의 `ubuntu-latest`(x86_64), 논리 프로세서 4개. 실행 51361132742, 브랜치 `feat/linux-android-boot-only`(99f35ce5a).
- Android 17 이미지 `17.0.0-16373615-9`. 이 이미지는 브랜치에서 새로 만든 것이 아니라 앞선 실행(51319939143)의 것이다.
- 화면은 화면 장치가 없는 Weston이다.

### 결과

| 값 | 첫 부팅 | 두 번째 부팅(같은 `/data`, ARM 번역기를 설치한 뒤) |
| --- | --- | --- |
| `dsa start`부터 부팅이 끝날 때까지(서비스의 기록) | 160.0초 | 47.8초 |
| SurfaceFlinger의 "Boot is finished" | 134.4초 | 27.4초 |
| 설정 앱이 그려질 때까지("Displayed") | 6.7초 | 읽지 않았다 |

- 첫 부팅의 160.0초에는 시스템 디스크의 사본을 만드는 17초가 들어 있다.
- 두 부팅의 logcat에 앱이나 시스템 프로세스가 죽은 기록(`FATAL EXCEPTION`, `Fatal signal`)과 응답하지 않은 기록(`ANR in`)이 없다.
- 부팅, 끄기, 추가 디스크를 붙인 다시 켜기가 한 번에 통과했다.

### 부팅을 막던 것

- **끝난 스레드를 기다리는 쪽이 깨지 않았다.** 병합 f366cdd74가 Linux 호스트의 `clear_tid()`(ac4729dee)를 남기고, 그것이 기대던 호스트 깨우기(ab61e4b22가 없앴다)를 잃었다. 커널이 깨우게 고쳤다(9a8f898a0).
- **밀린 인터럽트를 처리하는 자리에서 태스크가 양보하지 않았다.** 다시 양보하게 했다(ab49ceb5d).
- 둘 다 `develop`에는 없던 결함이다.

### 확인하지 않은 것

- **창의 그림.** 화면을 찍는 도구가 화면의 너비를 0으로 읽고 끝나서(`screenshot.c:101`) 그림이 없다. 창이 열렸다는 근거는 Android의 "Displayed" 기록과 시험의 판정이다.
- 실제 Linux PC, GPU, arm64, Android 16, 메모리, CPU.
- 이 브랜치에는 시험용 커밋이 섞여 있다. 제품의 수정만 골라 `feat/b8-memory-back` 위에 다시 놓고 같은 시험을 통과해야 한다.
- Linux 호스트의 게스트 프로세스가 게스트 커널의 메모리에 닿는 문제(R161, B16)는 그대로다. 이것을 막기 전에는 Linux 릴리스를 내지 않는다.

## R163. 시험용 기능을 뺀 커널을 PC에서 다시 잰 값과 공유 메모리의 내역 (2026-12-24)

### 환경

- 소유자의 PC(Windows 11 Pro 26300, 논리 프로세서 22개, RAM 32 GB). `feat/pc-boot`의 16c612490, Android 17 이미지 `17.0.0-16373615-9`.
- 앞의 측정(R158~R160)에 쓴 커널에는 CI의 부팅 시험용 기능(`CONFIG_HOSTED_TEST_MAPPED_APK`)이 켜져 있었다. 이번에는 끄고 새로 만들었다.
- 값은 전용 작업 집합의 합 + `dsa-kernel.exe`의 공유 작업 집합이다(공유는 한 번만 센다).

### 메모리 (두 번째 부팅, MiB)

| 상태 | 시험용 기능을 켠 커널 | 끈 커널 |
| --- | --- | --- |
| 첫 앱 뒤 | 493 + 719 | 568 + 641 |
| 창 없음 | 514 + 596 | 522 + 519 |
| 앱 하나 | 477 + 648 | 486 + 600 |
| 앱 하나를 연 채 쉼 | 387 + 605 | 386 + 553 |
| 창 없이 쉼 | 재지 못했다 | 311 + 543 = 854 |

시험용 기능의 몫은 약 50 MiB다. NFR-1의 목표(100 MiB 미만)와 아직 멀다.

### 속도와 디스크

- 부팅 47.8초. 앱이 표시될 때까지 계산기 1.17초, 시계 1.04초, 파일 2.8초, 설정 3.9초. 쉬는 동안 CPU는 코어 하나의 0.47%.
- 스왑은 0이고, 39초 동안 페이지 파일 쓰기도 0이다. 커널 프로세스의 쓰기는 앱을 쓴 직후 약 100 KB/s, 그 뒤 12~20 KB/s다(프로그램 사이의 파이프를 포함한 값).
- `/data`의 내용 파일은 작은 쓰기도 4 KiB 전체를 읽고 다시 쓴다(`data_write_iter`, 4900d4d19부터). 100바이트를 덧붙이면 약 41배다.

### 공유 메모리의 내역

`/proc/hosted_resident`의 표를 커널 로그에 1분마다 적는 측정용 커널로 다시 켜고, 창 없이 쉬는 상태(시작 뒤 약 3분)에서 읽었다. 이 부팅의 공유는 586 MiB이고 표의 합은 512 MiB다.

| 용도 | 호스트 메모리에 있는 양 (MiB) |
| --- | --- |
| 익명 쪽, 커널의 메모리에 있는 것 | 138 |
| slab | 90 |
| 익명 쪽, 프로세스의 메모리에 있는 것의 옛 자리 | 60 |
| 비어 있는 64 KiB 미만의 조각 | 45 (몇 분 뒤 76) |
| 용도를 모르는 것 | 39 |
| vmalloc (스레드 스택, 프로세서별 메모리) | 33 |
| 페이지 표 | 32 |
| 프로세서마다 쥔 빈 쪽 | 21 |
| 시작할 때 잡은 것 | 19 |
| 디스크 버퍼 11, slab 밖의 kmalloc 9, 공유 메모리 9, 파일 6 | 35 |

표와 공유의 차이에는 시스템 이미지의 파일 쪽(앞 부팅에서 43 MiB, 호스트의 파일 캐시)이 들어간다. 나머지 약 19~30 MiB는 같은 쪽을 두 주소에서 센 몫으로 보이지만 확인하지 않았다.

### 찾은 결함

- **프로세스로 옮긴 쪽의 옛 자리를 비우지 않는다(60 MiB).** 새 익명 쪽을 프로세스에 줄 때(`placed()`, e73e0469e)와 쓰기로 갈라진 쪽을 옮길 때(`copy_into()`, 3c8929b5a) 커널 메모리의 옛 내용이 남는다. 두 기능의 첫 커밋부터 있던 결함이다.
- **64 KiB보다 작은 빈 조각은 돌려주지 않는다(45~76 MiB).** 빈 쪽 보고가 64 KiB부터이기 때문이다. Android가 쉴 때와 프로세스가 끝날 때 한 번 훑어 돌려주기로 했다.
- **프로세서마다 쥔 빈 쪽이 쉬는 동안에도 남는다(21 MiB).**

### 하지 않기로 한 것: fork로 나눠 쓰다 혼자 남은 쪽을 프로세스로 옮기기

fork로 나눠 쓰던 익명 쪽 가운데 상대가 끝나 한 프로세스만 매핑하는 쪽이 커널의 메모리에 약 9 MiB 남는다(scudo 5.4, `.bss` 1.3, 스택 1.0, 그 밖). 이것을 그 프로세스의 메모리로 옮기는 일은 하지 않는다. 쪽은 지금도 한 벌뿐이라, 옮기면 커널의 몫이 9 MiB 줄고 프로세스의 몫이 9 MiB 늘어 합은 같다. 옮길 시점도 둘 다 맞지 않는다. 다음 쓰기(`wp_can_reuse_anon_folio`)는 다시 쓰지 않는 쪽에는 오지 않는다. 마지막 매핑 해제(`folio_remove_rmap_ptes`)에서 옮기면 쪽마다 매핑을 찾고 프로세스가 변경을 적용하기를 기다려야 하며(9 MiB에 약 2,300번), init과 zygote의 쪽은 다음 fork에서 커널의 메모리로 돌아와야 해서 앱을 켤 때마다 왕복한다. 비용과 시점은 코드를 읽고 판단한 것이고 재지 않았다. 소유 프로세스별로 보이는 값이 달라져야 할 이유가 새로 생기지 않는 한 다시 열지 않는다.

### 켜 둔 지 25분 뒤의 멈춤

07:26:38에 켠 Android의 `system_server`가 07:51:19에 Watchdog에 끝났다. 창 관리자의 잠금을 기다린 지 70초였고, zygote를 다시 시작해도 돌아오지 않았다. 원인은 조사 중이다. 이 커널에는 PR 2017(잃어버린 인터럽트)이 없다.

### 확인하지 않은 것

- 창 동작의 1.0.0 비교, FLO 같은 큰 앱, 그래픽 메모리.
- 클릭이 화면에 나올 때까지의 시간. 원인 후보 하나(프레임마다 창 텍스처를 다시 가져옴)는 PR 2018에서 고쳤고 PC에서 재지 않았다.

**그 뒤에 잰 값(2026-12-24, 소유자의 PC, 창 없음)**

- 남은 메모리 조각과 사본을 고친 빌드는 629 MiB(전용 346, 공유 283)였다. 두 번째 부팅에서 쟀다. 이미지에 고친 프레임워크가 없어 위의 854 MiB와 조건이 같지 않다.
- 게스트 프로세스들의 핸들은 45,125개에서 6,758개로 줄었다. 앞의 값은 2시간 반, 뒤의 값은 몇 분을 켠 뒤에 잰 것이라, 늘어나지 않는지는 더 오래 재야 안다.
- 빌드 `83a8dfbd1`은 567 MB(전용 334, 공유 233)였다. 이 합계에는 게스트 프로세스가 RAM에 쥔 파일 쪽(적어도 197 MB)이 빠져 있다. 뒤의 빌드는 이것을 합계에 넣으므로 숫자가 더 클 수 있다.
- `feat/b8-one-cache`가 고친 것은 앱 파일의 사본 47.8 MiB와 빈 추적 버퍼 31.2 MiB다.

## R164. DSL의 data.img를 호스트의 캐시로 쓰기(쓰는 DAX)와 PC의 메모리가 부족할 때 (2026-12-24)

질문: DSL의 사용자 디스크(`data.img`)를 게스트가 쓰는 DAX로 붙이면 그 쪽이 호스트의 캐시 자체가 된다. 그때 flush의 순서는 누가 지키는가. 커널 프로세스가 갑자기 끝나거나 전원이 나가거나 호스트의 디스크가 차면 무엇이 남는가. Linux와 macOS 호스트는 어떤가. PC의 메모리가 부족하다는 것을 게스트가 어떻게 이벤트로 아는가. `hosted_data`와 비교하면 어느 쪽인가.

답: **할 수 있고, DSL에는 `hosted_data`보다 쓰는 DAX가 맞다. 그러나 `dax=always`를 켜는 것만으로는 안 된다.** 더 만들어야 하는 것이 넷이다: flush가 view를 먼저 내보내기, 새 블록의 자리를 호스트의 디스크에 실제로 잡기, 새 내용이 저널보다 먼저 디스크에 닿기, 다 쓴 쪽을 놓기. 부족하다는 이벤트는 커널까지 이미 오지만, 커널의 캐시를 줄이는 데는 쓰이지 않는다. 구현은 하지 않았다.

### 지금

- `data.img`는 호스트의 캐시를 지나쳐 연다(Windows `FILE_FLAG_NO_BUFFERING`, Linux `O_DIRECT`, macOS `F_NOCACHE`). 파일의 내용은 게스트 커널의 페이지 캐시에 한 번 있다. 두 벌은 아니다.
- 그 캐시는 커널 프로세스의 메모리다. Windows에는 프로그램이 쓰는 메모리로 보이고, 대기 목록처럼 필요할 때 거둬 갈 수 있는 것이 아니다. 거두려면 페이지 파일에 써야 한다.
- 돌려주는 때는 Windows가 메모리를 거절했을 때뿐이다(1e2f6b3f0). PC가 느려지기 시작해도 줄지 않는다. 이 점은 VM의 캐시와 같다.
- `hosted_disk_writable`에 DAX가 없는 것은 처음부터의 설계다(`fs/disk.c`의 설명).

### 잰 것

방법: 소유자의 PC(Windows 11 Pro 26300, NTFS)에서 1 TB 희소 파일을 만들어 64 GiB view로 붙이고, 파이썬에서 Windows의 함수를 직접 불렀다. 게스트는 쓰지 않았고 한 번씩만 쟀다.

| 일 | 결과 |
| --- | --- |
| 구멍인 자리를 view로 쓰기 | 자리(할당)가 늘지 않는다. `FlushViewOfFile`이 끝나야 64 KiB가 늘어난다 |
| 바뀐 쪽이 없는 view 64 GiB 전체를 `FlushViewOfFile` | 26 µs, 이어서 `FlushFileBuffers` 103 µs |
| 바뀐 쪽 1개 | 217 µs + 165 µs |
| 흩어진 쪽 100개, 전체를 한 번에 | 21.3 ms + 1.0 ms |
| 흩어진 쪽 100개, 쪽마다 따로 | 26.6 ms + 5.9 ms |
| 흩어진 쪽 4,096개 | 1,094 ms + 7.3 ms |
| 캐시를 지나치는 핸들과 view를 함께 쓰기 | 서로가 쓴 것을 바로 읽는다(양쪽 방향 모두) |
| view가 붙어 있는 자리에 구멍 내기 | 된다. 자리가 준다 |

흩어진 쪽 하나에 약 210~270 µs다. 이 값은 모두 처음 쓰는 구멍이라 NTFS가 자리를 잡는 비용이 들어 있다. 이미 자리가 있는 쪽과 이어진 쪽의 값은 재지 않았다.

### flush의 순서

소스를 읽어 확인했다(6.18의 `fs/ext4`, `fs/jbd2`, `fs/dax.c`).

1. `fsync`는 `file_write_and_wait_range`로 내용을 내보내고, 저널을 커밋하고, 필요하면 장치에 flush를 보낸다. DAX에서는 첫 단계가 `dax_writeback_mapping_range`다. 바뀐 쪽을 모든 프로세스의 표에서 읽기 전용으로 되돌린 뒤 `dax_flush`를 부른다.
2. `dax_flush`는 아키텍처의 `arch_wb_cache_pmem`이다. 여기가 `FlushViewOfFile`(Linux `msync(MS_SYNC)`)을 부를 자리다. 지금 `arch/hosted`에는 없으므로, DAX만 켜면 `fsync`가 내용을 내보내지 않고 성공을 답한다.
3. `FlushViewOfFile`은 쓰기를 시작시킬 뿐 디스크의 쓰기 캐시까지는 보장하지 않는다. 뒤의 `FlushFileBuffers`가 그것을 한다. 저널의 커밋 블록은 `REQ_PREFLUSH | REQ_FUA`로 나가고, 지금의 디스크는 둘 다 `file_sync`(`FlushFileBuffers`)로 처리하므로 순서는 그대로 선다.
4. 이름표와 저널은 DAX가 아니다. 지금처럼 bio로, 캐시를 지나치는 핸들로 쓴다. 위 측정에서 두 길은 서로 어긋나지 않았다.
5. **지금보다 약해지는 것이 하나 있다.** ext4의 기본(`data=ordered`)은 새 블록의 내용을 디스크에 쓴 다음에 저널을 커밋한다. DAX에서는 블록을 0으로 채워 잡고(`EXT4_GET_BLOCKS_CREATE_ZERO`) 이 순서의 목록에 넣지 않는다. 그래서 `fsync` 없이 새 파일을 쓰고 이름을 바꾼 프로그램은, 전원이 나간 뒤 길이는 맞는데 내용이 0인 파일을 볼 수 있다. 막으려면 저널이 커밋되기 전에 새로 잡은 자리의 view를 내보내야 한다.

### 갑작스러운 끝

| 일 | 지금 | 쓰는 DAX |
| --- | --- | --- |
| 커널 프로세스가 갑자기 끝남 | 아직 내보내지 않은 내용(보통 30초까지)이 사라진다 | 쓴 내용은 호스트의 캐시에 남아 Windows가 나중에 쓴다. 커밋되지 않은 이름표는 사라진다. **지금보다 낫다** |
| 전원이 나감, `fsync`한 것 | 남는다 | 위 2가 있으면 남는다. 없으면 사라진다 |
| 전원이 나감, `fsync`하지 않은 것 | 순서가 지켜진다. 길이가 있으면 내용도 있다 | 위 5를 하지 않으면 0인 내용이 보일 수 있다 |
| 어느 쪽이든 ext4 자체 | 저널로 되돌린다 | 같다. 이름표의 길은 바뀌지 않는다 |

이 표는 소스와 운영체제의 규칙에서 얻은 것이고, 프로세스를 죽이거나 전원을 끊어 확인하지 않았다.

### 호스트의 디스크가 찼을 때

- **Windows:** 구멍을 view로 쓰면 그 순간에는 성공하고, 자리는 내보낼 때 잡는다(위 측정). 디스크가 차 있으면 `FlushViewOfFile`이 실패하거나, Windows가 뒤에서 쓰다가 내용을 잃는다. 쓴 프로그램은 모른다. 지금은 쓰기 자체가 오류로 끝나므로 이것은 새로 생기는 손실이다.
- **막는 법:** 0으로 채우는 요청(`REQ_OP_WRITE_ZEROES`)이 구멍을 내지 말고 자리를 실제로 잡게 한다. 지금은 버리기(discard)와 같이 구멍을 낸다. ext4는 새 블록을 쓰기 전에 반드시 이 요청을 하므로, 자리가 없으면 view에 닿기 전에 오류가 난다. 비용은 새 블록마다 0을 한 번 쓰는 것이다. 자리만 잡고 0을 쓰지 않는 방법이 희소 파일에서 되는지는 확인하지 않았다.
- **Linux:** 자리가 없는 구멍을 매핑으로 쓰면 그 자리에서 `SIGBUS`가 온다. 먼저 `fallocate`로 잡으면 오류를 돌려받는다.
- **macOS:** 구멍을 매핑으로 쓰다가 자리가 없을 때의 동작은 확인하지 않았다. `F_PREALLOCATE`로 먼저 잡는 것이 맞다.

### 다른 호스트

| | Windows | Linux | macOS |
| --- | --- | --- | --- |
| 바뀐 쪽 내보내기 | `FlushViewOfFile` | `msync(MS_SYNC)` 또는 `sync_file_range` | `msync(MS_SYNC)` |
| 디스크까지 | `FlushFileBuffers` | `fdatasync` | `F_FULLFSYNC` (지금의 `file_sync`와 같다) |
| 두 길의 일치 | 쟀다. 일치한다 | `O_DIRECT`와 매핑을 섞으면 보장이 약하다. 매핑과 같은 캐시를 쓰는 핸들로 이름표를 쓰는 편이 안전하다 | `F_NOCACHE`와 매핑을 섞는 경우를 확인하지 않았다 |
| 부족하다는 이벤트 | `LowMemoryResourceNotification` | PSI 트리거 | 메모리 압력 source(경고, 위험) |

순서를 정하는 코드는 공통(`fs/disk.c`와 `arch_wb_cache_pmem`)에 두고, 호스트마다 다른 것은 "이 범위를 내보내라"와 "이 자리를 잡아라" 두 호출뿐이다.

### PC의 메모리가 부족할 때

- 이벤트는 이미 있다. 호스트마다 하나씩 기다리고(`dsx/kernel/pressure.*.rs`), 커널에 `HOSTED_IRQ_PRESSURE`로 알린다(6d47f3094, 2e86edcb0). 주기적으로 묻는 곳은 없다.
- 그러나 그 신호는 `/proc/pressure/memory`에 트리거를 건 프로그램만 깨운다. Android에서는 `lmkd`가 건다. DSL의 배포판에서 누가 거는지는 확인하지 않았다. 커널 자신은 이 신호로 캐시를 줄이지 않는다.
- 필요한 것은 커널이 트리거를 하나 갖고, 신호가 오면 깨끗한 쪽과 slab을 한 번 거둬 호스트에 돌려주는 것이다. 거둔 쪽은 기존의 돌려주기(`mm/report.c`)로 나간다.
- Windows의 이 신호는 여유가 아주 적을 때 온다. 그래서 이것만으로는 "쓰지 않는 메모리는 PC의 것"이 되지 않는다. 늦게라도 돌려주는 안전장치이고, 평소의 답은 쪽이 처음부터 호스트의 캐시인 것이다.

### 세 가지의 비교

| | 지금 + 부족할 때 거두기 | 쓰는 DAX | `hosted_data` |
| --- | --- | --- | --- |
| 파일 내용이 있는 곳 | 커널 프로세스의 메모리 | 호스트의 캐시 | `read()`는 아무 데도 남기지 않는다. 매핑한 쪽은 그 프로그램의 메모리 |
| PC가 거둬 갈 수 있는 때 | 신호가 온 뒤 | 언제나(깨끗한 쪽) | 남는 것이 없다 |
| 같은 파일을 다시 읽기 | 캐시에서 | 캐시에서 | 디스크에서 다시 읽는다 |
| 작은 파일 많이 만들기 | ext4 그대로 | ext4 그대로 | 파일마다 호스트 파일이 하나(R121: 새로 만들기 280~348 µs) |
| `fsync` | 그대로 | 흩어진 새 쪽마다 약 0.2 ms | 호스트 파일의 flush(R121: 95 µs) |
| 순서와 길이 | ext4가 지킨다 | 위의 5를 만들어야 한다 | 이미 지킨다 |
| 디스크의 암호화 | 된다(`disk_key`) | 안 된다. 게스트가 보는 쪽이 파일의 쪽 그대로다 | 된다(fscrypt) |
| 새로 만들 것 | 적다 | 넷 | overlay의 위층으로 되는지부터 확인 |

- `hosted_data`가 DSA에 맞는 이유는 앱의 파일이 암호화되어야 하고, 앱이 자기 캐시를 갖기 때문이다. DSL은 컴파일과 패키지 설치처럼 작은 파일을 많이 만들고 같은 파일을 거듭 읽는다. 다시 읽을 때마다 SSD로 가는 것과 파일마다 호스트 파일을 만드는 것이 모두 손해다.
- DSL은 지금 `data.img`에 키를 주지 않는다(DSL의 코드에 `disk_key`가 없다). 그래서 DAX가 잃는 것이 없다. 나중에 암호화를 정하면 이 길은 닫힌다.

### 권하는 순서

1. 커널이 부족 신호에 캐시를 한 번 거둔다. 디스크의 순서를 건드리지 않고, DAX로 가도 이름표와 slab에 그대로 쓰인다.
2. 쓰는 DAX. 넷을 한 번에 넣는다. 하나라도 빠지면 내용을 잃는다.
   - `arch_wb_cache_pmem`이 view를 내보내고 오류를 돌려준다. 지금 `dax_flush`는 값을 돌려주지 않으므로 오류를 적어 두고 다음 flush가 답하게 해야 한다.
   - 0으로 채우는 요청이 자리를 실제로 잡는다.
   - 저널이 커밋되기 전에 새로 잡은 자리를 내보낸다.
   - `read()`가 끝난 쪽은 이미 하는 것처럼 커널 프로세스의 작업 집합에서 놓는다.

만들기 전에 재야 할 것:

- 게스트 프로세스가 compartment를 거쳐 쓴 쪽을 커널 프로세스의 `FlushViewOfFile`이 바뀐 쪽으로 보는가. 호스트 폴더의 `fsync`는 쪽을 먼저 떼어 이것을 해결한다(`fs/folder.c`의 `host_fsync`). DAX도 같아야 한다면 `fsync`마다 다시 붙이는 비용이 든다.
- `apt`, `git clone`, 빌드의 시간을 지금과 비교한다.
- `fsync` 중에 전원이 나간 경우(가상 디스크를 뽑는 것으로 대신할 수 있다).

### 같은 날의 다른 결정: 쪽을 미리 붙이는 것은 줄이지 않는다

- 쉬는 PC에서 프로세스 69개가 이미지의 쪽 31,354개(125,416 KiB)를 쥐고 있었고, 놓은 뒤 60초 동안 6,244개(24,976 KiB)가 돌아왔다. 이것은 잰 값이다.
- 건드린 쪽만 붙이도록 682491d18을 줄이면 약 75 ms(6,244개, 하나에 약 12 µs)가 앱을 켜는 때에 든다. 지금처럼 전부 붙이는 데는 많아야 31 ms(하나에 1 µs 미만)다. **이 비교는 앞서 잰 하나의 비용을 곱한 계산이고, 앱을 켜는 시간을 잰 것이 아니다.** PC에서 놓기 전후의 앱 시작을 재어 확인한다.
- 그래서 붙이는 양은 그대로 두고, 창이 하나도 보이지 않게 된 때에 한 번 놓는다.

## R165. 앱마다 자기 이름의 프로그램: 하드 링크를 Windows가 어떻게 보고 얼마가 드는가 (2026-12-24)

질문: 게스트 프로세스의 프로그램(`dsa-process.exe`) 하나에 앱마다 하드 링크를 만들어 그 이름으로 시작하면, Windows의 방화벽이 앱을 따로 보는가(FR-28). 그 대가로 메모리, 디스크, 시작 시간이 얼마나 드는가.

답: **따로 본다. 링크로 시작한 프로세스는 프로그램의 이미지 쪽을 다른 이름의 프로세스와 함께 쓰고, 복사본은 함께 쓰지 않는다.** 링크마다 드는 것은 만들 때 약 0.2 ms와 첫 시작 때 한 번 4~7 ms다. 단, 프로그램을 막는 방화벽 규칙은 ping을 막지 못한다. 소유자가 링크와 `.mui`를 쓰고 창과 프로세스를 한 줄로 묶기로 정했다(2026-12-25, INTENT D43).

**앱마다 다른 이름과 아이콘은 하드 링크와 그 옆의 `.mui` 리소스 파일로, 서명을 지닌 채 보인다.** 실제 `dsa-process.exe`에서 두 컴퓨터 모두 되었다. 조건은 프로그램 안의 아이콘을 언어 없음이 아니라 영어(미국)로 넣거나 아예 넣지 않는 것이다. 세션이 다른 창과 앱의 프로세스도 부모와 자식이면 작업 관리자에서 한 묶음이 된다. 다만 늘 묶이게 하려면 앱마다 프로세스가 하나 더 필요하다.

### 환경과 방법

| 실행 | 커밋 | 잰 것 |
| --- | --- | --- |
| 51578784790 | 2f53d0860 | 이름, 규칙, 서명, 업데이트와 제거, 링크를 만드는 시간, sparse 표시 |
| 51589135568 | e8ad19c1c | 메모리, 시작 시간, 세션 0의 서비스, ping |
| 51600102351 | 289cac6eb | 앱의 프로그램을 만드는 방식 비교의 첫 실행. 뒤의 실행으로 대신한다 |
| 51602383323 | d220360fb | 작업 관리자의 첫 실행. 뒤의 실행으로 대신한다 |
| 51604479178 | da9ee9b26 | 작업 관리자(모두 한 세션) |
| 51611582037 | 1e2fd2b98 | 방식 비교, 이름과 아이콘, Smart App Control의 감사 정책, 작업 관리자(세션 0의 일부) |
| 51615425477 | 409900685 | 실제 프로그램의 아이콘, 한국어 이름, 도는 링크의 이름 바꾸기, 세션이 다른 창과 프로세스의 묶음 |

- 컴퓨터는 GitHub의 러너 둘이다. Windows Server 2025(10.0.26100, x64)와 Windows 11 Enterprise(10.0.26200, arm64). 둘 다 가상 머신이고 논리 프로세서 4개, RAM 16 GB다.
- 시험 프로그램은 브랜치 `feat/firewall-probe`에 있고 병합하지 않는다. 컨테이너는 AppContainer 하나이고, 그 안에서 여러 이름의 프로세스를 시작했다.
- 메모리는 프로그램 둘로 쟀다. 코드 16 MiB를 모두 실행하는 시험용 프로그램과, 릴리스 설정으로 만든 `dsa-process.exe`(`feat/b8-next`의 841047f01, x64 1,618,432바이트, arm64 1,477,120바이트)다. 뒤의 것은 첫 입력을 기다리게 두고 이미지의 모든 쪽을 읽었다.
- 한 이름, 이름마다 링크, 이름마다 복사본으로 1, 2, 4, 8개를 시작했다. 순서를 돌려 가며 다섯 번 했고 매번 새 파일을 썼다. 복사본이 대조군이다.

### 이름과 규칙

- 링크는 시작 순서와 상관없이 프로세스 이름, TCP 연결의 주인, WFP app id, 방화벽 이벤트에서 모두 자기 이름으로 보였다(한 폴더의 링크와 폴더마다 둔 링크에서 각각 14번 중 14번). 서명은 모든 이름에서 유효했다. 심볼릭 링크는 원본의 이름으로 보인다.
- App-B를 막는 규칙은 App-B의 TCP(오류 10013)와 UDP(답이 없다)만 막았다.
- 들어오는 연결은 x64에서만, NAT 뒤의 컨테이너를 다른 컴퓨터로 삼아 확인했다. 허용 규칙이 없는 이름은 연결을 받지 못했다. 그래서 들어오는 연결의 규칙(D41)은 이름마다 있어야 한다.
- **세션 0의 서비스에서도 같다.** SYSTEM으로 도는 서비스가 제품의 `Container::open_for`와 `start_into`로 사용자의 토큰과 컨테이너를 써서 프로그램을 시작하고, 그것이 링크를 시작했다. 두 컴퓨터에서 이름이 링크의 것이었고, 막은 App-B만 나가지 못했다. 링크를 시작하는 부분은 시험 프로그램의 코드이고 제품의 `child.mingw.rs`가 아니다.
- Windows Installer가 프로그램을 바꾸면 링크는 옛 프로그램에 남고, 제거한 뒤에도 남는다. 링크를 다시 만들고 지우는 일은 DSA가 해야 한다. App-B가 도는 동안의 업데이트는 Restart Manager를 켰을 때 x64에서 3010, arm64에서 0으로 끝났고, 껐을 때는 둘 다 3010이었다.

### 앱마다 이름과 아이콘을 주는 방식 (실행 51611582037)

여섯 방식으로 앱 33개씩을 만들어 돌렸다. 두 값은 x64 / arm64다. `mui`는 서명한 실제 `dsa-process.exe`의 하드 링크 옆에 앱의 이름과 아이콘이 든 `en-US\<이름>.exe.mui`를 둔 것이다.

| | 지금(하나) | 링크 | **mui** | 앱마다 만든 작은 exe와 공용 DLL | 고친 복사본 | 작은 exe의 링크 |
| --- | --- | --- | --- | --- | --- | --- |
| 하나를 만드는 시간, ms | - | 0.48 / 0.78 | 6.07 / 9.34 | 7.16 / 8.44 | 9.78 / 12.62 | 0.46 / 0.81 |
| 서명 | 유효 | 유효 | 유효 | 없음 | 없음 | 유효 |
| Smart App Control의 감사 정책 | - | 막지 않음 | 막지 않음 | 막음(3076) | 막음 | - |
| 이미지의 함께 쓰는 부분, KiB | 1,584 / 1,444 | 같음 | 같음 | 1,536 / 1,392 | 0 | 1,548 / 1,404 |
| 이미지의 전용 부분, KiB | 16 / 20 | 16 / 20 | 16 / 20 | 40 / 44 | 1,584 / 1,448 | 24 / 28 |
| 프로세스 전체의 전용 메모리, KiB | 776~824 / 928~948 | 812~828 / 928~944 | 812~824 / 932~948 | 824~836 / 924~940 | 812~824 / 932~956 | 808~824 / 924~932 |
| 첫 시작부터 끝까지, ms | 4.99 / 9.00 | 7.86 / 21.68 | 7.88 / 21.73 | 7.82 / 22.08 | 7.96 / 22.21 | 7.63 / 18.72 |
| 그 뒤의 시작, ms | 4.94~4.96 / 8.96 | 5.03~5.04 / 8.98~8.99 | 5.00~5.01 / 9.04 | 5.06~5.07 / 9.06~9.20 | 4.91~4.92 / 8.93~8.96 | 5.14~5.18 / 9.17~9.23 |

- `mui`는 앱마다 디스크를 5,120바이트 쓴다. 시험의 단색 아이콘일 때의 값이고, 실제 아이콘이면 더 크다. 링크가 더하는 것은 NTFS의 이름 하나다.
- 위의 시작 시간은 프로세스가 끝날 때까지라서 아래 "시작 시간"의 표와 바로 비교하지 않는다.
- **이름은 실제 `dsa-process.exe`에서도 된다.** 작업 관리자와 `Get-Process`에 앱의 이름이 보였고, 표시 언어를 한국어로 바꿔도 같았다. 한글이 든 이름(`Probe 메모 mui`)도 파일 이름, 설명, 작업 관리자에서 그대로 보였다(51615425477).
- 언어 중립 이름을 따로 묻는 프로그램에는 원본의 이름(`Process host for Android™`)이 보인다.
- **아이콘은 프로그램 안의 아이콘이 어느 언어로 들어 있는지에 달렸다.** 제품은 지금 언어 없음(0)으로 넣고, 그때는 두 컴퓨터에서 늘 DSA의 로고가 보였다(51611582037). 서명하기 전에 같은 아이콘을 영어(미국)로 옮기거나 빼면 `.mui`의 아이콘이 보였다(51615425477). 아이콘을 읽는 Windows 함수 다섯이 모두 앱의 색을 냈고 작업 관리자에도 그 색이 보였다. Windows Server 2025와 Windows 11에서 같았고, 한국어 표시에서도 같았다. 영어로 옮기면 앱이 아닌 프로세스에는 DSA의 로고가 남는다.
- 그 실행에서도 서명은 유효했고 감사 정책은 막지 않았다. `mui`의 첫 시작은 x64에서 9.12 ms, arm64에서 21.89 ms, 그 뒤는 5.83~5.92 ms와 8.77~8.84 ms였다. 하나로 쓰는 프로그램은 5.68~5.75 ms와 8.71~8.83 ms였다. 전용 메모리는 820~840 KiB와 928~948 KiB로, 하나로 쓸 때(780~832, 924~940)와 비슷했다.
- 프로세스가 도는 동안 이름과 아이콘 파일을 바꾸기, 새 이름의 링크를 하나 더 만들기, 도는 링크와 `.mui`를 지우기, 릴리스의 프로그램을 옮기고 새것을 두기가 모두 되었다. 아무것도 돌지 않을 때 앱 전체를 지우는 것도 되었다. 도는 링크의 이름 바꾸기도 되었다(51615425477).
- 같은 파일의 `.mui`만 바꾸면 이름은 바로 바뀌지만, 셸이 파일마다 간직한 아이콘(`SHGetFileInfo`)은 옛것으로 남았다. 새 이름의 링크에서는 새것이 보였다. 제품은 셸에 파일이 바뀌었다고 알려야 한다.
- `.mui`는 원본의 버전과 파일 이름으로 만든 값으로 원본에 묶인다. 링크도 옛 파일에 남는다. 그래서 DSA를 업데이트하면 링크와 `.mui`를 함께 다시 만들어야 한다.
- 감사 정책은 Microsoft의 예시 정책에 시험 인증서를 믿게 한 것이다. Smart App Control의 클라우드 평판은 들어 있지 않다.

### 작업 관리자의 묶음 (실행 51604479178, 51611582037, 51615425477)

- **묶이려면 창과 프로세스가 부모와 자식이어야 한다.** 어느 쪽이 부모여도 되고, 자식이 AppContainer 안에 있어도 된다. 이름, AppUserModelID, 작업 개체(job)가 같은 것만으로는 묶이지 않았다.
- 부모와 자식이어도 프로그램과 이름이 모두 다르면 묶이지 않았다(Probe Mixed와 Probe Other). 이름이 같으면 서로 다른 파일이어도 묶였다(Probe Twin, 한 세션).
- 묶음에서 "작업 끝내기"를 하면 모두 끝난다. 창은 닫으라는 요청(WM_CLOSE)을 받고, 창이 없는 프로세스는 바로 끝난다(0x1).
- **창이 없는 세션 0의 프로세스는** Windows Server 2025에서 그것을 시작한 서비스의 묶음 안에, Windows 11(arm64)에서 백그라운드 프로세스의 따로 된 줄로 보였다. 그 줄에서 "작업 끝내기"를 하면 그 프로세스만 끝났다.
- **세션이 달라도 부모와 자식이면 묶인다.** 컨테이너의 프로세스는 세션 0, 창은 세션 2였고 두 컴퓨터의 결과가 같았다.

| 방법 | 시작 | 작업 관리자 | 묶음의 "작업 끝내기" |
| --- | --- | --- | --- |
| 창의 부모가 세션 0의 프로세스, 제품과 같은 작업 개체 | 거부(접근 거부, 오류 5). 벗어나게 시작해도 같다 | 따로 | 그 프로세스만 끝남(0x1) |
| 같은 것, 벗어남을 허용하는 작업 개체 | 그냥 시작하면 거부, 벗어나게 시작하면 됨 | 앱 아래 한 묶음(2) | 창은 WM_CLOSE, 프로세스는 0x1 |
| 같은 것, 작업 개체 없음 | 됨 | 한 묶음(2) | 같음 |
| 세션 0의 프로세스의 부모가 사용자의 창, 제품과 같은 작업 개체 | 됨 | 한 묶음(2) | 같음 |
| 같은 것, 작업 개체 없음 | 됨 | 한 묶음(2) | 같음 |
| 프로세스도 사용자의 세션, 창의 부모 | 됨 | 한 묶음(2) | 같음 |

- 거부는 부모를 여는 때가 아니라 `CreateProcess`에서 났다. Microsoft의 문서는 한 작업 개체의 프로세스가 모두 한 세션에 있어야 한다고 한다. 벗어날 수 있으면 되고 벗어날 수 없으면 거부되었으므로 이것이 원인으로 보인다.
- 창을 연 쪽은 관리자 권한이었다. 보통 권한의 창 관리자가 같은 일을 할 수 있는지는 재지 않았다.
- **제품에서 늘 묶이는 길은 하나뿐이다.** 바로 가기로 앱을 열면 창이 앱의 프로세스보다 먼저 있으므로 창이 자식일 수 없다. 앱을 백그라운드에 둔 채 창을 다시 열면 앱의 프로세스가 먼저 있으므로 창이 부모일 수 없다. 두 경우를 모두 묶으려면 둘보다 오래 사는 부모 프로세스가 앱마다 하나 필요하다. 한 프로세스의 전용 메모리로 어림하면 앱마다 약 0.8 MiB(x64), 0.9 MiB(arm64)다. 이 세 프로세스의 조합을 세션을 나누어 재지는 않았다.

### 메모리

서로 다른 세 방법이 같은 답을 냈다.

| 방법 | 한 이름 | 링크 | 복사본 |
| --- | --- | --- | --- |
| 이미지의 한 쪽을 쥔 프로세스 수(`QueryWorkingSetEx`), 1, 2, 4, 8개일 때. 7이 최댓값이다 | 1, 2, 4, 7 | 1, 2, 4, 7 | 1, 1, 1, 1 |
| 같은 이미지의 프로세스가 함께 쓰는 구역에서 센 수, 8개를 차례로 시작 | 1~8 | 1~8 | 모두 1 |
| 16 MiB 프로그램 하나가 끝날 때 컴퓨터에 돌아온 메모리, x64 | 2.3 MiB | 2.3 MiB | 16.2 MiB |
| 같은 것, arm64 | 2.2 MiB | 2.2 MiB | 16.1 MiB |

- 첫 줄은 두 프로그램과 두 컴퓨터에서 같았다. 둘째 줄은 16 MiB 프로그램에만 있다. 셋째와 넷째 줄은 8개가 끝날 때의 값을 8로 나눈 것의 다섯 번 중 중앙값이다.
- `dsa-process.exe`의 이미지는 x64에서 함께 쓰는 1,584 KiB와 전용 16 KiB, arm64에서 1,444 KiB와 20 KiB다. 전용의 양은 이름을 주는 방식과 상관없이 같았다. 첫 입력을 기다리는 동안 실제로 메모리에 있던 함께 쓰는 부분은 216 KiB(x64)와 228 KiB(arm64)뿐이다.
- `dsa-process.exe` 하나가 끝날 때 돌아온 메모리는 x64에서 한 이름 276 KiB, 링크 270 KiB, 복사본 1,875 KiB다. arm64에서는 다른 프로그램의 움직임이 이 크기보다 커서 이 값으로 판단할 수 없다. 거기서는 첫 줄의 방법이 답한다.
- 앞의 실행(51578784790)의 계수기는 복사본에도 7을 냈다. 그 값은 버린다. 그때는 컨테이너 안의 프로세스가 자기에게 물었고 이번에는 밖에서 물었다. 그것이 원인인지는 확인하지 않았다.

### 시작 시간

`CreateProcess`를 부른 때부터 `main`의 첫 줄까지, 섞은 순서로 50번씩 잰 중앙값(ms)이다. 같은 프로그램의 프로세스 하나가 늘 돌고 있었다.

| | x64, 0.6 MB | x64, 16 MB | arm64, 0.6 MB | arm64, 16 MB |
| --- | --- | --- | --- | --- |
| 프로그램 자신 | 6.48 | 3.78 | 5.80 | 3.64 |
| 링크, 첫 시작 | 10.63 | 7.44 | 12.60 | 10.65 |
| 링크, 그 뒤 | 6.49 | 3.81 | 5.79 | 3.68 |
| 복사본, 첫 시작 | 10.78 | 7.80 | 12.74 | 11.11 |
| 복사본, 그 뒤 | 6.52 | 3.78 | 5.75 | 3.67 |

- 새 이름의 첫 시작만 x64에서 약 4 ms, arm64에서 약 7 ms 더 걸린다. 0.6 MB 프로그램은 서명했고 16 MB 프로그램은 서명하지 않았으므로 두 크기를 서로 비교하지 않는다.
- **Defender의 몫은 재지 못했다.** x64에서는 실시간 보호가 꺼져 있었고, arm64에서는 켜져 있었지만 두 컴퓨터 모두 `C:\`와 `D:\`가 제외 목록에 있었다. 보통의 PC에서는 첫 시작이 더 걸릴 수 있다.
- 다시 부팅한 뒤에 첫 시작의 값을 또 내는지는 재지 않았다.

### 디스크와 만드는 시간

- 링크 하나를 만드는 데 0.12~0.23 ms, 복사본은 0.65~1.12 ms였다(0.6 MB 프로그램). 링크는 파일의 내용을 늘리지 않는다. 늘어나는 것은 NTFS의 이름 하나이고, 그 크기는 재지 않았다. 복사본은 앱마다 프로그램의 크기(x64 약 1.6 MB)만큼 든다.
- 규칙 하나를 PowerShell(`New-NetFirewallRule`)로 만드는 데 중앙값으로 x64에서 0.8초, arm64에서 23초가 걸렸다. PowerShell을 새로 시작하는 시간이 들어 있다. 제품은 COM(`INetFwRules`)으로 만들며 그 시간은 재지 않았다.

### ping

- **프로그램을 막는 규칙은 ping을 막지 못했다.** x64에서 컨테이너 밖의 App-B는 막은 뒤에도 가까운 컴퓨터의 답을 받았다. arm64에는 답하는 상대가 없어 확인하지 못했다. 이름을 주는 방식과는 상관없는 결과다.
- **컨테이너 안에서는 규칙이 없어도 ping이 되지 않았다.** `IcmpCreateFile`이 두 컴퓨터에서 접근 거부(오류 5)로 끝났다. 시험의 컨테이너에는 네트워크 능력 셋만 있었다. 제품도 앱의 프로세스에서 같은 함수를 부르고(`dsx/kernel/echoes.mingw.rs`), CI는 ping을 컨테이너 밖의 실행에서만 확인한다. 그래서 제품에서도 안드로이드의 ping이 되지 않을 것으로 보이지만(추정), 제품으로 확인하지 않았다.

### 소스에서 읽은 것

- develop 955cec366과 Android 17 빌드 16373615를 읽었고, 돌려 보지 않았다. 호스트 프로세스는 fork 때가 아니라 자식이 처음 자기 코드로 돌아갈 때 시작된다. zygote는 fork 전에 패키지 이름을 안다. 그래서 zygote가 fork 직전에 커널에 알리면 프로세스를 두 번 시작하지 않고 앱 이름의 링크로 시작할 수 있다. TCP와 UDP의 호스트 소켓은 이미 앱의 호스트 프로세스가 만든다.
- 링크와 규칙은 LocalSystem으로 도는 서비스(`dsa-hostd.exe`)가 만들 수 있고, 서비스에는 권한을 묻는 창이 없다. 서비스는 앱이 설치된 것을 이미 에이전트에게서 듣지만, 그 목록에는 런처 아이콘이 있는 앱만 있고 설치가 끝난 뒤에 온다. 첫 프로세스가 시작되기 전에 링크와 규칙이 있어야 하므로 이 둘을 고쳐야 한다.

### 확인하지 않은 것

- Windows 11 x64, 실제 PC, 제외 목록이 없는 Defender, Smart App Control의 클라우드 평판, 한국어 Windows(표시 언어만 바꾸어 보았다), 실제 인터넷 필터(Techloq, GenTech).
- 실제 안드로이드 프로세스를 링크로 시작하는 것. 구현하지 않았다.
- 창 프로그램(`dsa-app-window.exe`)을 같은 방식으로 만드는 것. 시험한 실제 프로그램은 `dsa-process.exe`뿐이다.
- `.mui`가 없는 링크는 아이콘과 설명을 원본과 함께 쓴다. 그래서 작업 관리자의 설명은 모든 앱에서 같다.

### sparse 표시의 비용

실행 51578784790에서 NTFS(4 KiB 클러스터)의 파일에 sparse 표시를 한 것과 하지 않은 것을 세 번씩 비교했다(64 KiB씩 256 MiB, 4 KiB씩 32 MiB). 표시는 6~15 µs가 걸렸다. 아래는 다른 파일을 함께 쓰지 않은 경우의 중앙값이다(표시함 / 안 함).

| | x64 | arm64 |
| --- | --- | --- |
| 64 KiB씩 쓰기 | 959 / 983 ms | 747 / 746 ms |
| 64 KiB씩 쓴 파일을 끝까지 읽기 | 476 / 468 ms | 642 / 626 ms |
| 4 KiB씩 쓰기 | 326 / 335 ms | 541 / 539 ms |
| 그 파일에서 아무 4 KiB 읽기 | 92 / 93 µs | 102 / 102 µs |

중앙값에는 뜻있는 차이가 없고, 조각 수는 표시보다 실행마다 더 달랐다. x64의 표시한 파일에서 한 번씩 튄 값(끝까지 읽기 4,011 ms, 아무 4 KiB 읽기 870 µs)이 있었다. 조각이 각각 1개와 97개뿐이라 조각 때문은 아니며, 원인은 모른다.

## R166. 커널을 앱의 칸 안에서 돌릴 때와 밖에서 돌릴 때의 Android 17 부팅 (2026-12-26)

질문: 앱의 시스템 콜을 앱의 격리 칸 안에서 커널이 바로 처리하면(X-FR-33, `kernel_process.inside`) 부팅과 CPU가 얼마나 달라지는가.

답: **아직 느려진다.** 부팅은 34.0초에서 44.0초로, 부팅까지의 CPU 시간은 약 104초에서 약 137초로 늘었다. 쓴 CPU가 앱의 프로세스에 표시되는 몫은 49%에서 60%로 늘었다. 콜 하나는 안에서 훨씬 싸지만, 페이지를 처음 만지는 일과 `fork` 뒤의 복사, `mmap`이 이 커밋에서는 안에서 더 비쌌다. 그 가운데 페이지 폴트와 `fork` 뒤의 복사, `mmap`은 뒤에 고쳤고, 고친 커널로는 아직 부팅하지 않았다.

환경: 커널 483b04099, 호스트 0b962ef40(PC 시험용), Android 17 x86_64, Core Ultra 7 155H, RAM 31.5 GB, Windows 10.0.26300. 부팅 다섯 번을 밖, 밖, 안, 밖, 안의 순서로 했다. 첫 번은 이미지의 첫 시작이라 뺐다. PC에서 다른 일이 돌고 있었고(부하 60~87%), 그래서 절대값은 조용한 PC보다 나쁘다.

| | 밖(2) | 밖(4) | 안(3) | 안(5) |
| --- | --- | --- | --- | --- |
| 부팅, ms | 35,926 | 32,003 | 47,705 | 40,389 |
| 그동안의 PC 부하 | 71% | 69% | 87% | 60% |
| 부팅까지의 CPU, 커널 프로세스 / 앱, 초 | 54.64 / 54.27 | 50.17 / 48.22 | 57.66 / 89.59 | 51.53 / 75.56 |
| 부팅 뒤 20초의 CPU, 커널 프로세스 / 앱, 초 | 24.42 / 16.20 | 17.25 / 11.98 | 17.05 / 18.03 | 21.34 / 17.94 |
| 앱 셋을 켠 채 15초의 CPU, 커널 프로세스 / 앱, 초 | 1.25 / 1.31 | 1.09 / 0.92 | 1.52 / 2.95 | 1.48 / 1.92 |
| 시계, 설정, 계산기의 첫 화면, ms | 761 / 996 / 752 | 845 / 823 / 691 | 1,492 / 1,236 / 691 | 916 / 882 / 822 |
| 메모리, 전용 + 한 번 센 공유, MiB | 598 + 773 | 587 + 760 | 550 + 785 | 585 + 788 |

- 한 가지 일의 값을 같은 PC에서 쟀다(커널 2f4bd238f, 바쁜 PC, 중앙값, 밖 → 안, µs). `getppid` 23.1 → 0.85, 시각 읽기 23.4 → 1.40, 스레드 깨우기 24.9 → 1.08, 캐시에 있는 파일 1 MiB 읽기 1,314 → 86, 파이프 64 KiB 216 → 12.7, 신호 301 → 228. 반대로 첫 터치 49.4 → 71.3, `mmap`하고 만지고 `munmap` 132 → 222, 공유 메모리의 쪽 48.8 → 88.8, `fork` 뒤의 복사 87 → 143이었다.
- 앱 쪽에서 늘어난 31.3초를 이 값과 부팅의 횟수로 나누면 `fork` 뒤의 복사가 최대 13.9초, `mmap` 등이 7.3초, 첫 터치가 3.7~6.6초, 콜 도중에 칸을 나가는 비용이 1.5~2초다. 싸진 콜로 준 것이 15~21초다. 이것은 계산이고 잰 것이 아니다. 커널 프로세스의 10~12초는 이것으로 설명되지 않는다.
- 뒤에 고친 것: `fork` 뒤의 복사(eb2c625e6), `mmap`(ef7888d11, 048068f0b), 폴트를 칸 안에서 끝내기(PR 2155), 자는 프로세서를 앱의 프로세스가 깨우기와 콜 끝의 일(PR 2160).

결정: 기본은 밖으로 둔다. X-FR-33은 안에서 돌 때의 전체 CPU가 밖보다 적어야 기본이 된다. 다음에는 시간이 어디로 갔는지 세는 커널로 안과 밖을 한 번씩 부팅한다.

## R167. 프로세스 하나를 시작하는 값: WSL1, WSL2, DSL과 끝난 프로세스를 물려주는 방식 (2026-12-26)

질문: 새 구조에서 프로세스를 만드는 값이 WSL과 얼마나 다르고, 무엇으로 줄일 수 있는가.

답: **지금은 WSL1보다도 훨씬 느리다.** `fork`와 끝, `wait`까지 WSL1이 1.7~2.3 ms, WSL2가 0.21~0.29 ms, DSL이 32~36 ms다. 값의 대부분은 Windows가 프로세스와 격리 칸을 만드는 데 든다. 끝난 프로세스를 비워 같은 프로그램의 다음 자식에게 주면 그 부분이 0.6 ms로 준다.

환경: R166과 같은 PC, WSL 3.0.5.0, 커널은 앱의 칸 밖에서 돈다. 시험 프로그램은 세 곳에서 같은 것이다.

| ms | WSL1 | WSL2 | DSL |
| --- | --- | --- | --- |
| `fork`, 끝, `wait` | 1.7~2.3 | 0.21~0.29 | 32~36 |
| `vfork`, `exec` | 2.6~3.5 | 0.43~0.52 | 42~45 |
| `fork`, `exec` | 6.6~7.7 | 0.51~0.67 | 53~59 |

- 한 프로세스에서 프로그램 50개를 차례로 바꿔 돌렸다. 앞의 것이 아무것도 남기지 않으면 중앙값 266 µs, 커널의 메모리 100쪽을 남기면 385 µs, 자기 메모리 100쪽을 남기면 585 µs(90%에서 829 µs)였다. 같은 PC에서 새 프로세스는 약 28 ms다.
- 다음에 필요할 프로세스를 미리 만드는 예측기(X-FR-23)는 짧은 프로그램 50개를 이어 돌릴 때 중앙값을 28.0 ms에서 15.7 ms로 줄였다. 짧은 프로그램이 이어질 때는 만드는 속도가 한계다.
- 물려주기까지 넣은 `fork`의 추정은 커널이 밖일 때 2~13 ms, 안일 때 1~3 ms다. 추정이고 구현하지 않았다.

결정: 목표는 WSL2이고 적어도 WSL1보다 빠르게 한다(소유자, 2026-12-26). 물려주기는 한 번 쓴 프로세스를 다시 쓰지 않는다는 X-FR-23과 어긋나므로 소유자의 결정을 기다린다.

## R168. Android 17 부팅에서 커널 프로세스의 CPU가 간 곳 (2026-12-26)

질문: 커널을 앱의 칸 밖에 둔 부팅에서 커널 프로세스의 CPU 시간이 어디에 쓰이는가.

답: **CPU 약 69초의 3분의 1이 커널 자신의 코드이고, 나머지는 거의 호스트를 부르는 값과 자고 깨는 값이다.** 다음에 줄일 것은 주소 공간 전체 비우기다. 커널이 칸 안에서 돌아도 남는 비용이기 때문이다.

환경: 커널과 호스트 84d581f39(시간을 세는 옵션 `CONFIG_HOSTED_TEST_SPENT`), Android 17 x86_64, R166과 같은 PC, 부하 59%, 부팅 한 번(46.2초). 세는 비용이 들어 있어 R166의 숫자와 바로 견주지 않는다. 커널이 뜬 지 45초에 읽었다.

| 어디 | 초 | 횟수 |
| --- | --- | --- |
| 커널 자신의 코드 | 23.4 | |
| 프로세서가 자고 깨기 | 10.1 | |
| 게스트 스레드를 돌리라고 넘기기(`guest_run`) | 8.0 | 139만 |
| 디스크(`file_write`, `file_clear`, `file_read`) | 8.2 | 8,680 |
| 쪽 복사(`page_copy`) | 4.6 | 25만 |
| 앱 메모리에 닿기(`page_reach`) | 4.5 | 128만 |
| 쪽 붙이기(`space_map`) | 3.5 | 83만 |
| 락(`lock_kick`, `lock_wait`, `lock_got`) | 3.1 | 517만 |

이 값은 경과 시간이라 CPU 시간의 합과 꼭 맞지 않는다.

- 호스트에 알릴 일 약 209만 번 가운데 118만 번이 주소 공간 전체 비우기(`flush_tlb_mm`)에서 왔고, 이미 아는 쪽을 4,270만 번 다시 훑었다. `madvise`와 `munmap`이 18.6초를 썼는데 호스트를 기다린 것은 1.0초뿐이다. 나머지의 큰 몫이 이 훑기라는 것은 추정이고, 어느 경로가 부르는지는 아직 세지 않았다.
- 커널을 칸 안에 둔 부팅은 0.44초에서 멈춰 재지 못했다. 시간을 세는 코드(4e7497f56, develop에는 없음)가 스케줄러의 락을 쥔 채 같은 락을 잡는 `task_sched_runtime()`을 불렀다. 코드에서 확인한 결함이고, 이번 멈춤이 그것이었는지는 고친 커널로 다시 부팅해야 안다. CI에는 커널을 칸 안에 둔 Android 부팅이 없어 PC에서 처음 드러났다.

결정: 바뀐 자리만 호스트에 알리게 고친다. 고친 셈 코드로 안과 밖을 다시 부팅한다.

## R169. NTFS가 잡아 둔 공간을 잃는 때 (2026-12-26)

질문: `fallocate`로 잡아 둔 공간이 Windows 호스트에서 뒤쪽을 지우면 왜 사라지는가.

답: NTFS는 파일마다 어디까지 쓰였는지(valid data length) 한 곳만 기억한다. 구멍을 가질 수 있는 파일에서 그 뒤를 `FSCTL_SET_ZERO_DATA`로 지우거나 그 뒤에 쓰면, 사이에 있던 공간이 64 KiB 단위로 사라진다. 4 MiB를 잡고 14바이트만 쓴 파일에서 1~2 MiB를 지웠더니 64 KiB~1 MiB도 함께 없어졌다(Windows 10.0.26300).

- 일반 사용자의 권한으로 쓰지 않고 막는 방법은 찾지 못했다. `SetFileValidData`는 관리자만 가진 권한이 필요하고, 구멍 표시를 떼면 모든 구멍에 공간이 잡히며, `FileAllocationInfo`는 구멍 안을 채우지 않는다.
- Linux의 `lseek(SEEK_HOLE)`은 잡아 두고 쓰지 않은 자리도 구멍으로 답한다. 둘을 가르려면 `FIEMAP`이 필요하다.

결정: 그 사이에 잡아 둔 공간에만 0을 한 번 쓴다(DSX PR 459). 사용자의 공유 폴더에서는 호스트의 다른 프로그램이 같은 곳에 쓰고 있을 수 있어 하지 않는다.

## R170. 커널을 칸 안에 둔 부팅을 다시 잰 값과, 부팅을 멈추게 한 두 결함 (2026-12-26)

질문: 폴트, `fork` 뒤의 복사, `mmap`, 깨우기를 고친 뒤에는 커널을 앱의 칸 안에서 돌리는 것이 밖보다 나은가.

답: **아직 아니다. 처음으로 이 코드가 끝까지 부팅했지만 48.5초로 밖(37.4초, 43.7초)보다 느리고, 앱 프로세스의 CPU가 100.6초로 밖(57.4초, 61.0초)보다 많다.** 커널 프로세스의 CPU는 57.7초로 밖(57.8초, 61.5초)과 거의 같다.

환경: `develop` 22a645106에 PR 2192와 PC 전용 두 커밋을 더한 프로그램, 커널 4321203b2, Android 17 x86_64, R166과 같은 PC(Core Ultra 7 155H, Windows 26300). 시간을 세는 빌드이고 PC의 부하는 안 94%, 밖 88%와 70%였다. 안은 한 번, 밖은 두 번 쟀으므로 작은 차이는 뜻이 없다. 같은 PC에서 1.x의 부팅은 16.7~18.8초다. 앱 프로세스를 느린 코어에서 돌리지 않게 한 PR 2196은 들어 있지 않다.

| | 밖 | 안 |
| --- | --- | --- |
| 부팅 | 43.7, 37.4초 | 48.5초 |
| 앱 셋을 켠 채 15초의 CPU, 커널 + 앱 | 1.14 + 1.56, 1.00 + 1.41초 | 1.19 + 2.70초 |
| 설정, 계산기를 여는 시간 | 886, 849 / 729, 607 ms | 1,558 / 815 ms |
| 커널에 낸 요청(부팅 전체, 37.4초인 부팅) | 1,492,143건 | 988,051건 |
| 커널이 요청에 일한 시간 | 53.9초 | 53.2초 |
| 붙인 커널 메모리 조각(64 KiB) | 39,967개 | 273,659개 |

- 앱의 CPU가 는 까닭으로 자료가 가장 지지하는 것은 조각이다. 23만 개가 더 붙었고, 조각마다의 값으로 셈하면 10~25초다. 커널의 일이 앱으로 옮겨 온 몫은 의도한 것이다. 틱도 거의 듣지 않고 2.3초쯤 이어진 실행이 다섯 번 있었는데 CPU를 쓴 것인지는 이 자료로 알 수 없다.
- 커널 프로세스가 줄지 않은 까닭은 요청이 34% 줄어든 대신 하나의 값이 36 µs에서 54 µs로 는 것이다. 남은 요청이 무엇인지는 이 빌드가 세지 않았다.
- 시간을 세는 답은 바로 앞에 물은 뒤의 값만 말한다. 부팅 전체는 모든 답을 더해야 한다. 마지막 답을 전체로 읽어 "앱 CPU 60초의 자리를 모른다"고 한 때가 있었는데 틀린 것이다.
- 이 코드가 0.46초에 멈추던 결함: 칸 안의 커널 코드가 페이지 폴트를 내면 프로세서가 스레드의 자리에 링 0의 `cs`와 `ss`를 적는데, 링 3으로 돌아가는 길이 그것을 되돌리지 않았다. 8f5ebc27b에서 생겼고 PR 2192로 고쳤다.
- 세는 코드가 커널의 주소를 앱의 표에서 찾다가 게스트 프로세스 10개를 끝냈다. 그래서 안의 값은 다시 시작된 프로세스의 몫만큼 부풀었을 수 있다. 같은 커밋에서 생겼고 PR 2195로 고쳤다.

결정: 이미 가진 조각은 묻지 않고 붙이고(PR 2200), 조각을 받는 값 자체를 줄인다. 스레드의 CPU 사이클과 커널 코드를 나온 까닭을 세어 다시 잰다. 기본은 끔이다.

## R171. 부팅을 네 번 다시 잰 값과, 부팅이 누구를 기다렸는지 (2026-12-26)

질문: 디스크, 부팅 순서, 커널 메모리 조각의 고침(PR 2200, 2204, 2205, 2206, 2207)이 부팅을 얼마나 줄였는가. 시작을 정하는 스레드는 무엇을 기다리는가.

답: **결함에 걸리지 않은 부팅 하나는 27.1초로, 앞의 37.4초와 43.7초(R170)보다 짧다. 나머지 셋은 결함에 걸렸으므로 속도로 읽지 않는다.** 1.x의 16.7~18.8초보다는 여전히 길다.

환경: `develop` 23eb8d87d에 PC 전용 두 커밋을 더한 것(18b93af4d), Android 17 x86_64, R166과 같은 PC. 시간과 기다림을 세는 빌드다. 안과 밖을 번갈아 한 번씩, 모두 네 번 쟀고 PC의 부하는 73~93%였다.

| 순서 | 커널 | 부팅 | 부팅까지 CPU, 커널 + 앱 | 무슨 일이 있었나 |
| --- | --- | --- | --- | --- |
| 1 | 안 | 62.0초 | 52.95 + 69.59초 | 19.3초에 `netd`가 상태 1로 끝나 Android가 다시 시작했고, 43.3초에 한 번 더 시작했다 |
| 2 | 밖 | 27.1초 | 44.03 + 47.17초 | 없음 |
| 3 | 안 | 44.2초 | 35.34 + 72.19초 | 23.7초에 `netd`가 상태 1로 끝나 Android가 다시 시작했다 |
| 4 | 밖 | 54.8초 | 77.67 + 45.14초 | `ueventd`의 스레드가 모두 약 29초를 잤다(`ro.cold_boot_done` 29,205 ms) |

- 두 번째 부팅에서 시작을 정하는 스레드(init, zygote, system_server의 주 스레드)는 모두 8.47초를 기다렸다. 앞서 13초로 셈한 것보다 적다. 깨운 뒤 돌기까지는 0.04초뿐이라, 늦게 깨는 것은 문제가 아니다.
- 기다린 상대는 `e2fsck` 1.40초(저널을 되감음), `vdc` 0.63초, `apexd` 0.50초와 0.49초, `dsa-channeld` 0.40초, `android.display` 0.35초 순서다. zygote가 뜨기 전의 기다림이 4.5초로 가장 크다. 한 가지를 없애서 크게 주는 자리는 없다.
- 앱 없을 때의 `dsa memory`는 밖 571~648 MiB, 안 678 MiB다. 세 번째의 1,387 MiB는 다시 시작한 직후의 값이라 비교하지 않는다. 1.x는 422 MiB다.
- 게스트의 쪽을 미리 갖추는 `WHvAdviseGpaRange`는 한 쪽에서도 부르는 편이 빠르다. 새 쪽 하나에 부를 때 10.2~11.4 µs, 만지게 둘 때 13.5~15.4 µs이고, 32쪽에서는 36.5~39.7 µs와 278~321 µs다(500번씩 세 번의 중앙값). "한두 쪽에서는 부르지 않는다"는 후보는 버렸다.

결정: `netd`가 끝나는 까닭과 `ueventd`가 자는 까닭을 먼저 고치고 다시 잰다. 그 전의 안과 밖의 차이는 속도의 비교가 아니다.

## R172. Windows에서 앱이 강제로 끝나는 것을 먼저 듣는 방법 (2026-12-26)

질문: 다른 프로그램이 앱을 끝낼 때 그 앱이 하던 커널의 일을 마치게 할 수 있는가. 커널을 앱의 칸 안에서 돌리려면(INTENT D45) 이것이 필요하다.

답: **된다. Windows의 조용한 종료 감시(silent process exit monitoring)는 끝나는 프로세스를, 우리가 정한 프로그램이 끝날 때까지 살려 둔다.** 문서는 프로그램을 띄운다고만 적고 기다린다고는 적지 않으므로, 이것은 잰 동작이다.

환경: GitHub의 Windows Server 2025(26100.34034) 러너. DSX의 실행 51905863694, 51906328902, 51910511485, 51916076299, 51919791265. 소유자의 PC에서는 재지 않았다.

| 끝내는 방법 | 결과 |
| --- | --- |
| 디버그 특권을 켠 `TerminateProcess`, `taskkill /f` | 20번씩 모두 답할 때까지 살아 있었다. 그동안 앱의 일은 멈추지 않았다 |
| 작업 관리자의 프로세스 탭과 세부 정보 탭, 관리자와 보통 권한 | 여섯 장면 모두 5초 뒤에도 살아 있었다 |
| 듣고 일을 마친 뒤 나가기, 컨테이너와 격리 칸 안의 앱 | 1,000번 모두 되었다. 993번은 락을 쥔 때였다. 락을 놓기까지 중앙값 0.6 µs, 가장 길게 25.9 ms |
| `TerminateJobObject` | 알려 주지 않는다 |

- 끝낼 권한을 앱에서 빼는 방법만으로는 모자란다. 보통 권한은 막히지만, 관리자의 `taskkill /f`와 특권을 켠 프로그램은 1,000번 모두 끝냈고, 관리자로 뜬 작업 관리자는 그 특권을 스스로 켠다. 감시가 보통 권한에도 듣기 때문에 권한을 뺄 까닭도 없다.
- 세부 정보 탭에서는 알림이 약 5초 늦다. 우리 프로그램이 만들어져 첫 줄을 돌기까지에서 들고 까닭은 모른다. 앱은 그동안 살아 있다.
- 격리 칸 안의 시험 코드는 짧은 일만 한다. 진짜 커널의 긴 콜에서 안전한 자리까지 가는 시간은 재지 않았다.
- 드는 값: 설치할 때 `HKLM`에 실행 파일의 이름을 적는다. 강제로 끝날 때 약 0.2초가 더 든다. 악성 코드도 쓰는 자리라 보안 프로그램이 의심할 수 있다.

결정: 레지스터를 적어 두는 방식(`feat/kernel-work-kept-join`) 대신 이 방법을 core에 둔다. 스스로 끝날 때의 값, 작업 개체, 파일 이름마다의 설정을 잰 뒤 구현한다.

## R173. 소켓을 만든 프로세스의 마지막 핸들이 닫히면 진행 중인 연결이 취소된다 (2026-12-26)

질문: Windows에서 컨테이너의 인터넷 연결이 왜 대부분 시간 초과로 끝나는가.

답: **게스트 프로세스가 만든 소켓으로 커널 프로세스가 `ConnectEx`를 시작한 뒤, 게스트 프로세스가 가진 그 소켓의 마지막 핸들이 닫히면 Windows가 연결을 취소한다(오류 103).** `closesocket`이든 `CloseHandle`이든 같다.

방법과 결과: 소유자의 PC에서 게스트 프로세스의 소켓으로 40번씩 연결했다. 그대로는 31~34번이 0.5 ms쯤에 끊겼고, 게스트 프로세스가 핸들을 하나라도 쥐고 있으면 한 번도 끊기지 않았다. 처음에 의심한 "연결을 시작한 스레드가 끝나면 취소된다"는 아니었다. 소켓이 완료 포트에 묶여 있어 고치기 전의 코드로도 그 시험이 통과했다. 이미 맺은 연결의 읽기는 핸들이 닫혀도 이어진다.

결정: 커널 프로세스가 `DUPLICATE_CLOSE_SOURCE`로 핸들을 가져오고, 게스트에 하나도 남지 않은 뒤에 연결을 시작한다(PR 2218). 고친 뒤 40번 모두 이어졌고, Windows의 Docker 시험이 CI에서 처음으로 통과했다(DSX 실행 51916834882).

## R174. 커널을 앱 안에 둔 부팅에서 Android가 다시 시작한 원인 (2026-12-26)

질문: R171의 켬 부팅 둘에서 `netd`가 상태 1로 끝나고 system_server가 사라진 까닭은 무엇인가.

답: **앱을 담은 호스트 프로세스가 스스로 포기하고 끝난 것이고, 자리는 둘이다. 둘을 고친 뒤의 부팅 하나에서는 한 번도 나지 않았다.** 앱이 받은 EFAULT는 원인이 아니라 결과였다.

환경: 고치기 전은 31f525557(`develop` fe0ac916b와 PC 전용 둘), 고친 뒤는 ef0ef5418(`develop` 89e323978과 PC 전용 둘). R166과 같은 PC, Android 17 x86_64, 실패한 콜을 적는 커널(`HOSTED_TEST_ANSWERS`)이다.

| | 고치기 전 | 고친 뒤 |
| --- | --- | --- |
| `cannot run`(호스트 프로세스가 포기함) | 4번 | 0번 |
| binder의 -14 | 2번 | 0번 |
| zygote의 시작 | 2번 | 1번 |
| 부팅 | 59.3초 | 74.8초 |

고친 뒤의 부팅은 다른 빌드와 시험이 함께 돌던 때라 속도로 읽지 않는다.

- 하나: `a thread cannot leave on its way into the kernel's code or back`. 페이지 폴트의 처리기로 가는 데 필요한 쪽을 Windows가 가져오는 동안 멈춤이 오면 폴트가 가상 프로세서에 남고, 다음에 도는 다른 코드에서 터진다. 추론이고, 기록 18번 가운데 17번이 새 프로세스의 첫 실행 바로 뒤라는 것과 맞는다. 실행이 끝날 때 그 폴트를 거둔다. 8f5ebc27b(PR 2155)부터 있었다.
- 둘: `showing a part of a file failed with 0x000001e7`(487). 커널 메모리의 조각이 사라질 때 커널 프로세스가 앱에 먼저 알리고 그다음 밖에서 뗐다. 앱도 알림을 듣고 같은 것을 떼므로 둘이 엇갈린다. 역시 추론이다. 먼저 떼고 그다음 알린다. 8795cc558(PR 2131)부터 있었다. 이때 PC의 여유 메모리는 2.7 GiB였다.
- 셋째 결함은 AMD에서만 난다. `sysretq`에 줄 값에 링 3의 비트가 빠져 있었다. Intel은 스스로 더하고 AMD는 더하지 않으므로, AMD에서는 콜 뒤의 첫 페이지 폴트가 앱을 끝낸다. PR 2242로 고쳤다. CI의 러너에서 `init`이 0.28초에 끝난 것이 이것이다.

결정: 재시작이 없는 것을 여러 번 확인하고, 조용한 PC에서 안과 밖을 번갈아 다시 잰다.

## R175. 커널이 이름을 놓은 파일이 빈 파일이 되는 결함 (2026-12-26)

질문: DSL에서 배포판을 끄기 직전에 쓴 파일이 왜 0바이트가 되는가.

답: **`hosted_data`가 ext4에 길이를 적으려고 파일의 dentry를 찾고, 없으면 `ENOENT`로 포기했다.** 커널은 아무도 쓰지 않는 dentry를 놓으므로, 길이를 아직 적지 않은 파일의 것도 놓을 수 있다. DSA의 `/data`도 같은 코드다.

방법과 결과: 배포판을 끌 때마다 `syncfs`가 `No such file or directory`로 실패하는 것이 기록에 나왔다(DSX 실행 51929053302). 커널의 첫 프로그램 시험에 파일을 쓰고 `drop_caches`로 이름을 놓게 한 뒤 `syncfs`를 부르는 것을 넣었다. 고치기 전의 커널에서는 200바이트인 파일의 길이가 0이고, 고친 커널에서는 200이다(소유자의 PC, Linux 호스트 x86_64).

결정: 이름이 없으면 `d_obtain_alias()`로 이름 없는 dentry를 얻는다(DSX PR 530). 4900d4d19(2026-12-19)부터 있었고, 이름을 적극적으로 놓기 시작한 a0e2b6819(2026-12-24) 뒤로 더 잘 났을 것이다.

## R176. 작업 관리자가 앱을 묶는 규칙과, 끝을 먼저 듣는 방법의 남은 값 (2026-12-26)

질문: 앱마다 한 줄이 되지 않는 까닭은 무엇인가. 조용한 종료 감시는 스스로 끝나는 프로그램을 얼마나 늦추는가.

답: **소유자의 PC(Windows 26300)에서는 서비스가 띄운 것이 모두 서비스의 줄에 들어간다. 앱의 부모를 누구의 자식도 아니게 띄우니 앱마다 한 줄이 됐다. 감시는 프로그램이 `NtTerminateProcess`로 스스로 끝나면 값이 들지 않는다.**

- GitHub의 러너(26100, 26200)에서는 두 모양 모두 앱마다 한 줄이라 재현되지 않았다. 러너에서 부모와 자식이 한 줄이 되는 것은 파일 이름이 같을 때뿐이었다(여섯 쌍 가운데 하나).
- 스스로 끝나는 시간의 중앙값(100번씩, 러너 26100): 감시가 없으면 1.2~1.5 ms, 감시하면 `process::exit`가 38.5 ms, `NtTerminateProcess`가 1.2 ms다. 오류 보고 서비스를 끄면 모두 1.2~1.7 ms이므로, 늦는 것은 그 서비스에 묻는 시간이다.
- 세부 정보 탭에서 끝낼 때 알림이 5.7~6.0초 늦던 것은 알림 프로그램이 콘솔 프로그램이어서였다. 콘솔이 없으면 0.1~0.9초다.

결정: PR 2246으로 앱의 부모를 떼고, 게스트 프로세스는 `NtTerminateProcess`로 끝난다. 알림 프로그램에는 콘솔이 없다.

## R177. 칸 안에서 시간을 읽을 때 기다려야 하는 길이 (2026-12-27)

**질문.** 시간을 한 번 읽을 때마다 341 ns를 기다린다(R153, 6849aa821). 순서를 지키면서 얼마나 줄일 수 있는가.

**방법.** Windows 11 빌드 26300, Core Ultra 7 155H(논리 프로세서 22개, TSC 2.995 GHz), WHP. 파티션 하나와 호스트의 스레드가 공유 메모리로 묻고 답하는 탐침이다. 단위는 TSC 눈금이다.

| 잰 것 | 결과 |
| --- | --- |
| 한 코어의 두 스레드로 64번 물은 범위의 폭 | 절반 146~156, 90% 210~338, 99% 356~528 |
| 스레드가 둘인 두 코어 | 절반 564~628, 99% 882~1,016 |
| 스레드가 하나인 두 코어 | 절반 536~860, 99% 1,406~1,542 |
| 묻는 횟수를 256으로 늘림 | 한 코어에서 절반 132~144. 거의 같다 |
| 한 파티션의 프로세서 4개 | 차이가 하나로 맞는다(파티션 5개 모두) |
| 가장 빠른 소식 뒤에 읽은 시각, 호스트에서 호스트로 | 모든 코어 쌍에서 늦다(가장 작은 값 48) |
| 같은 것, 한 파티션의 두 프로세서 | 가장 나쁜 값 -32(11 ns). 다른 두 번은 +5와 +2 |
| 같은 것, 프로그램에서 호스트로 | 가장 나쁜 값 -21(7 ns) |
| 두 코어에서 따로 찾은 차이 | 많아야 127(42 ns) 다르다 |

- **기다림은 폭의 한도, 프로세서끼리의 어긋남, 버린 나머지의 합이다.** 먼저 읽은 쪽은 자기 폭이 아니라 다른 모든 프로세스의 폭 가운데 가장 큰 것만큼 기다려야 한다. 그래서 한도를 커널이 시작할 때 한 번 정해 모두에게 알리고 바꾸지 않는다.
- **카운터를 옮기는 방법은 기다림을 줄이지 못한다.** TSC를 다시 쓰거나 `TSC_ADJUST`로 맞춰도 얼마나 어긋났는지 모르는 양은 그대로다.
- **어긋남의 몫 64 ns(192눈금)는 그대로 둔다.** 본 것의 합은 32 + 127 = 159눈금(53 ns)이다. 이 PC 한 대의 값이므로, 커널 프로세스가 시작할 때 한 코어에서 다른 모든 코어에 물어 확인한다. 너무 다르면 프로그램이 시간을 커널에 묻는다.

**결정.** 한 코어의 두 스레드로 재고 한도를 80 ns로 한다. 지키지 못하는 컴퓨터는 256 ns다. 눈금은 64에서 32로 줄인다. 기다림은 155 ns다. 실제로 줄어든 시간과, 다른 컴퓨터에서의 값은 아직 재지 않았다.

## R178. 뗀 메모리가 나중에 만든 가상 프로세서에 남는 까닭과 막는 방법 (2026-12-27)

**질문.** 격리 칸에서 떼거나 바꾼 페이지를, 그 뒤에 만든 가상 프로세서가 계속 읽고 쓴다(R109). 커널이 거둔 페이지에 새 스레드가 쓰면 다른 앱과 커널의 자료가 바뀐다. 어떤 컴퓨터에서 일어나고, 무엇을 하면 멈추는가.

**방법.** GitHub의 Windows x64 러너에서 페이지를 뗀 뒤 새 프로세서로 닿는 시험을 되풀이하고, 닿기 전에 하는 일을 하나씩 바꾸었다. 러너는 모두 가상 머신이다.

| 본 것 | 결과 |
| --- | --- |
| AMD EPYC 7763, 9V74, 9V45 | 20번 가운데 20번 일어난다 |
| Intel Xeon 8573C | 일어나지 않는다 |
| 이미 있던 프로세서가 게스트 명령을 하나 돌림 | 멈춘다 |
| 이미 있던 프로세서를 멈추게만 함, 새 프로세서가 스스로 돌림, 한 번 더 떼기 | 멈추지 않는다 |
| 고치지 않은 커널로 DSL 시험 전체(실행 52043090462) | 다섯 대 가운데 두 대에서 커널이 죽는다 |
| 고친 커널로 DSL 시험 전체(실행 52057320273, 52057271713) | 열 대 모두 통과한다 |

**결정.** 새 프로세서는 이미 있던 프로세서가 `hlt` 하나를 돌 때까지 게스트 코드를 돌리지 않는다(PR 2279). 칸이 쉬어서 돌 프로세서가 없었던 때도 같다. 확인하지 못한 것: 가상 머신이 아닌 AMD 컴퓨터에서 일어나는지, 하이퍼바이저 안의 원인. 별개로 Intel Xeon 8573C에서 파일 시스템 오류가 한 번 있었고(실행 52056235829), 고침이 있는 40번과 없는 60번을 되풀이해도 다시 나오지 않아 원인을 모른다.

## R179. Linux 호스트에서 창 크기를 바꿀 때 가끔 늦는 까닭과 PR 2305의 효과 (2026-12-27)

**질문.** 창 크기를 바꾸면 거의 언제나 7 ms 안에 끝나는데, 가끔 수백 ms가 걸린다. GC가 쪽을 옮기는 시간이 원인인가, 그 비용을 줄이면 지연이 줄어드는가.

**방법.** GitHub 러너 한 대(AMD EPYC 9V45)에서 이미지와 커널은 하나로 두고, `dsa-kernel`과 `dsa-process`만 두 커밋의 것으로 바꿔 가며 Android 17을 켰다. 커밋마다 세 번 켜고, 켤 때마다 창 크기 시험을 세 번 돌렸다(실행 52074064313). 앞은 develop `11b9508e9`, 뒤는 옆으로 이어진 쪽을 한 번에 부탁하는 `50d7ec4b0`이다.

| 잰 것 | 앞 | 뒤 |
| --- | --- | --- |
| 크기를 바꾼 횟수 | 144 | 144 |
| 중앙값 | 7 ms | 6 ms |
| 95백분위 | 130 ms | 18 ms |
| 99백분위 | 684 ms | 39 ms |
| 150 ms를 넘은 횟수 | 7 | 1 |
| system_server의 GC 한 번(중앙값) | 540 ms | 424 ms |
| 옮긴 쪽 하나에 드는 메모리 변경 | 80.2 µs | 76.9 µs |

**결정.** PR 2305를 병합했다. 95백분위는 1.x의 23~41 ms보다 짧다. 다만 쪽 하나의 비용은 이 CPU에서 4%만 줄었으므로, 지연이 줄어든 것이 모두 그 비용 때문이라고는 말할 수 없다. 뒤의 144번 가운데 한 번은 361 ms였고 원인을 모른다. 다른 CPU와 arm64에서는 번갈아 재지 않았다.

## R180. 게스트의 운영체제 가운데 실제로 읽는 양 (2026-12-27)

**질문.** 게스트의 운영체제를 설치하지 않고 읽는 만큼만 두면 디스크가 얼마나 주는가. 켤 때마다 같은 곳을 읽는가.

**환경.** Core Ultra 7 155H, RAM 31.5 GB, Windows 11 빌드 26300. Android 17 이미지 17.0.0-16373615-9.

| 잰 것 | 값 |
| --- | --- |
| Android 17이 부팅에서 붙인 시스템 디스크의 조각(64 KiB씩) | 2,468.0 MiB 가운데 780.4와 782.9 MiB(두 번) |
| 두 번 모두 붙인 조각 | 764.9 MiB, 98% |
| Windows 26H2 Professional의 파일(같은 내용은 한 번) | 14.01 GiB |
| 이 PC에서 프로세스 308개가 올린 `C:\Windows`의 파일 973개 | 1,769.7 MiB 가운데 쓰는 쪽 253.0 MiB, 조각으로 598.5 MiB |
| 메모장 하나가 올린 파일 132개 | 262.5 MiB 가운데 쓰는 쪽 15.5 MiB, 조각으로 60.7 MiB |
| 파일의 일부만 청하기 | Microsoft의 ISO 서버와 GitHub 릴리스 모두 206으로 답함(64 KiB에 0.25와 0.66초) |
| 켜진 채로 희소 파일의 조각 비우기 | 섹션으로 열려 있고 다른 조각이 붙어 있어도 됨. 붙어 있는 조각을 비우면 그 뷰가 0으로 읽힘 |

견줄 크기: Wine은 Arch에서 592.9 MB, Debian에서 743 MB이고 접두어가 더 든다(배포판의 패키지 정보).

**재지 않은 것.** 빈 `/data`의 첫 부팅, 앱을 연 뒤, Android 16, Ubuntu, ARM64. Windows의 값은 그때 메모리에 있던 쪽이라 읽은 양의 아래쪽 끝이고, 프로세스 266개는 열지 못했다.

**결정.** D50. 설계는 이 값 위에서 DSL부터 구현한다.

## R181. 부팅에서 격리 칸을 나오는 일을 줄인 두 변경의 효과 (2026-12-27)

**질문.** 새 메모리를 칸 안에서 주는 것(PR 2310)과, 스레드가 칸 안에서 스스로 프로그램으로 돌아가는 것(PR 2312)이 Android의 부팅을 얼마나 줄이는가.

**방법.** Core Ultra 7 155H, RAM 31.5 GB, Windows 11 빌드 26300에서 Android 17을 변경 전과 후의 빌드로 번갈아 세 번씩 켰다. 두 변경은 따로 비교했다.

| 잰 것 | 전 | 후 |
| --- | --- | --- |
| PR 2310: 칸을 나오지 않고 준 새 쪽 | 0 | 158,000 가운데 87,000 |
| PR 2310: 게스트 프로세스의 CPU 시간 | 82~85초 | 85초 |
| PR 2310: 부팅(중앙값) | 26.0초 | 25.1초 |
| PR 2312: 레지스터를 쓴 횟수 | 673,000~692,000 | 159,000~171,000 |
| PR 2312: 레지스터를 쓴 시간(모든 스레드의 합) | 10.1~10.5초 | 2.1~2.9초 |
| PR 2312: 부팅 | 37.7, 30.4, 28.6초 | 32.4, 28.1, 24.7초 |

PR 2312의 첫 번째 쌍은 다른 프로그램을 빌드하는 동안 재어 둘 다 길다.

**결정.** 둘 다 병합했다. 새 쪽 때문에 칸을 나오는 일은 부팅이 느린 주된 원인이 아니었다. 절반 넘게 없앴지만 CPU 시간은 그대로다. 이 두 변경은 Windows x64에만 있다.

## R182. WSA가 앱 하나로 쓰는 메모리 (2026-12-27)

**질문.** 견줄 기준인 WSA는 같은 PC에서 메모리를 얼마나 쓰는가.

**방법.** R181과 같은 PC에서 WSA-Next 15.0.20261208.2(Android 15, WSA의 Windows 쪽 프로그램을 쓰는 커뮤니티판)로 FLO 하나를 켰다. 프로세스마다의 전용 작업 집합과 커밋을 Windows의 성능 값으로 읽었다. 한 번 쟀고, 재는 동안 PC의 여유 메모리는 대체로 1~2 GiB였다.

| 때 | 가상 머신의 RAM | 가상 머신의 커밋 | WSA 전체의 RAM(전용) |
| --- | --- | --- | --- |
| 1분 | 5,287 MiB | 5,507 MiB | 5,497 MiB |
| 3분 | 4,037 MiB | 5,379 MiB | 4,240 MiB |
| 6분 | 4,056 MiB | 5,280 MiB | 4,259 MiB |
| 앱을 닫고 3분 | 3,842 MiB | 5,182 MiB | 3,984 MiB |

6분에 WSA 전체의 커밋은 5,925 MiB이고, 공유하는 몫까지 더한 RAM은 4,471 MiB다. 1분 뒤 PC의 여유 메모리는 104 MiB까지 줄었다.

**재지 않은 것.** Microsoft가 낸 마지막 WSA, 여유 메모리가 넉넉할 때의 값, 되풀이한 값.

**결정.** 논문의 서론에 6분의 값을 쓰고, 제출하기 전에 세 번 다시 잰다.

## R183. 호스트에 돌려준 메모리가 예전 내용으로 읽힐 때 (2026-12-28)

**질문.** PC의 메모리가 부족할 때 부팅 중이던 Android의 커널 프로세스가 죽은 까닭은 무엇인가.

**방법.** 죽은 커널의 덤프를 그 빌드의 `vmlinux`로 풀었다. 그다음 시험 빌드에 스위치를 넣어, 호스트의 메모리가 부족하다는 말을 50 ms마다 커널에 전하고(`50 50`), 거기에 더해 돌려준 쪽의 기록(`struct page`)이 앞선 내용으로 읽히게 했다(`50 50 older`). R181과 같은 PC에서 번갈아 부팅했다. PC의 메모리는 실제로 채우지 않았다.

| 스위치 | 부팅 | 결과 |
| --- | --- | --- |
| `50 50` | 2번 | 모두 정상(부족을 448번과 512번 전함) |
| `50 50 older` | 3번 | 모두 커널이 죽음(11.3, 12.1, 26.5초) |

**알아낸 것.** 커널은 호스트에 돌려준 기록이 0이거나 마지막 내용일 것으로 믿는다. Windows의 `DiscardVirtualMemory`는 내용이 정해지지 않는다고만 말한다. 앞선 내용이 돌아오면 쓰이는 쪽이 빈 쪽으로 보이고, 이 순서를 따라가면 덤프에 있던 값이 나온다. 1c44a1a8e(2026-12-19)부터 그렇다.

**Windows의 답.** CI의 Windows Server에서 여섯 가지 방법으로 4,096쪽씩 돌려주고 읽었다(`dsx-memory`의 `older` 예제, 실행 52151358248). 모두 0으로 읽혔고 앞선 내용은 한 쪽도 없었다.

**확인하지 않은 것.** Windows 11인 PC에서의 답. 스위치를 켠 부팅이 죽은 자리(`split_page_memcg`)는 덤프의 자리(빈 쪽의 목록)와 다르다.

**결정.** Windows의 답과 상관없이 고친다. 약속되지 않은 것에 기대지 않는다. `CONFIG_DEBUG_VM`을 켠 커널은 기록을 돌려주지 않아 이 결함을 가리므로, 되풀이하는 시험에는 켜지 않는다.

같은 되풀이에서 다른 결함도 나왔다. 84d612ddf(PR 2331)가 모든 파일의 항목을 장치의 쪽 번호로 읽어, 메모리가 부족한 PC에서 부팅 세 번 가운데 두 번 커널이 죽었다. PR 2336으로 고친 뒤 19번이 모두 정상이었다.

**남은 결함.** 앞선 내용을 흉내 내지 않고 부족만 전한 부팅(`20 30`)에서도 빈 쪽의 목록이 깨진다. 커널 71dbf0423으로는 34번 가운데 한 번이었다. 그때의 기록에서 앞쪽(0x10624)은 자기가 목록의 끝이라 하고, 뒤쪽(0x10684)은 자기 앞이 0x10624라고 한다. 앞쪽에 한 마지막 쓰기가 없거나 옛 값으로 덮인 모양이다. 원인은 아직 모른다.

**고친 뒤.** 원인은 목록을 떠나는 블록의 안쪽 기록을 새로 쓰지 않은 것이었다. `page_reporting_process`가 블록을 뺀 뒤 `__move_freepages_block`이 그 안쪽의 앞선 기록을 읽고, 이미 옮긴 쪽을 목록에서 한 번 더 뺀다. b5ba49afb는 목록을 떠나는 블록의 안쪽 기록을 항상 새로 쓰고, 압축하는 동안에는 기록을 호스트에 돌려주지 않는다. R181과 같은 PC에서 커널 3cfb7310e로 다시 켰다.

| 스위치 | 고치기 전 | 고친 뒤 |
| --- | --- | --- |
| `20 30 older` | 4번 모두 깨짐 | 5번 모두 정상 |
| `20 30` | 34번 가운데 1번 깨짐 | 52번 모두 정상 |

`older`의 결과는 이 순서를 고쳤다는 근거가 된다. `20 30`만으로는 부족하다. 34번에 한 번 나던 결함이라면 52번이 우연히 모두 정상일 확률이 약 21%다. 되풀이 한 번은 앞 부팅의 파일이 아직 열려 있어 시작하지 못했고 세지 않았다. 이 고침은 부팅의 다른 변경과 함께 CI(실행 52192483251)를 기다리며, 아직 `develop`에 없다.

## R184. Android 이미지를 조각으로 받을 때의 서버와 업데이트 (2026-12-28)

**질문.** Android의 시스템 이미지를 통째로 받지 않고 64 KiB 조각으로 받으면(D50) GitHub의 릴리스에서 되는가, 그리고 업데이트에서 바뀐 조각만 받으면 얼마나 받는가.

**방법.** 이미 낸 `system.vhdx`에 작은 범위 요청을 보냈다(소유자의 PC, 한 번씩). 업데이트는 CI에서 이미 낸 이미지 셋(16, 16.1, 16.2)의 파일 시스템을 풀어 조각의 SHA-256을 견줬다(실행 52172937264).

| 서버에 물은 것 | 답 |
| --- | --- |
| 범위 하나 | 206 |
| 한 요청에 떨어진 범위 둘 | 501 |
| 프로토콜 | HTTP/1.1만 |
| 연결을 유지한 64 KiB 한 번 | 0.19~0.57초 |
| 넘겨받는 서명된 주소 | 1시간 뒤 끝남 |

| 업데이트 | 전체 | 옛 이미지에 없는 조각 |
| --- | --- | --- |
| Android 17 x86_64, 16에서 16.1 | 2,281 MiB | 1,530 MiB |
| Android 17 x86_64, 16.1에서 16.2 | 2,281 MiB | 1.0 MiB |
| Android 17 arm64, 16에서 16.1 | 2,154 MiB | 1,100 MiB |
| Android 17 arm64, 16.1에서 16.2 | 2,154 MiB | 1,175 MiB |
| Android 16 x86_64, 16에서 16.1 | 1,986 MiB | 1,521 MiB |
| Android 16 x86_64, 16.1에서 16.2 | 1,986 MiB | 0.8 MiB |

**알아낸 것.** 16.1에서 16.2로 가는 업데이트는 x86_64에서 1 MiB만 다른데 arm64에서는 `system`의 92%가 다르다. 다른 파일 시스템은 두 아키텍처 모두 거의 같으므로, 바뀐 내용이 많은 것이 아니라 파일의 자리가 밀린 것으로 본다(확인하지 않았다). 지금의 배치로는 받는 양이 운에 달려 있다.

**재지 않은 것.** Android 16 arm64(받는 도중 연결이 끊겼다), 빈 `/data`의 첫 부팅이 읽는 양(같은 실행이 재고 있다), 많은 요청을 GitHub가 막는지.

**결정.** 이미지를 부팅이 읽는 순서로 놓아 긴 범위 하나로 받는다. 큰 파일은 64 KiB 경계에서 시작하고, 앞 이미지의 순서를 이어받는다.

**그 뒤에 잰 것.** 빈 `/data`의 첫 부팅이 방송이 끝날 때까지 시스템 디스크에서 읽는 양이다. 뒤는 이미지에 든 앱의 해시를 미리 준 판이다(PR 2352, 2356). Android의 `NetworkWatchlistService`가 하루에 한 번 앱을 통째로 읽어 해시하던 일이 없어졌다(실행 52172937264, 52197959608).

| 이미지 | 앞 | 뒤 |
| --- | --- | --- |
| Android 17 x86_64 | 1,326 MiB | 807 MiB |
| Android 17 arm64 | 1,232 MiB | 789 MiB |
| Android 16 x86_64 | 1,144 MiB | 739 MiB |
| Android 16 arm64 | 1,083 MiB | 742 MiB |

## R185. Linux 호스트에서 공유 쪽의 첫 터치와 시스템 콜을 넘기는 시간 (2026-12-28)

**질문.** 공유 쪽의 첫 터치가 느린 몫은 어디에 있는가. 커널에 콜을 넘기고 받는 왕복을 줄일 수 있는가.

**방법.** CI의 `ubuntu-latest`(EPYC)와 `ubuntu-24.04-arm`(Neoverse-N2)에서 단계마다 시각을 적었다(실행 52208507509, 52270002990). 값은 가운데 값이다.

**첫 터치.** 커널의 일을 6 µs로 흉내 낸 줄이다.

| 단계 | arm64 | x86_64 |
| --- | --- | --- |
| 매핑 스레드가 시작하기까지 | 0.5 µs | 1.2 µs |
| 매핑 | 2.6 | 4.8 |
| 스레드가 답을 받기까지 | 1.1 | 1.7 |
| 다시 하는 터치 | 1.1 | 1.4 |
| 제품의 첫 터치 전체 | 25.6 | 27.3 |

매핑 스레드는 커널이 일하는 동안 이미 깨어난다. 이 길에서 더 줄일 수 있는 것은 많아야 1.6~2.9 µs이고, 같은 코드를 두 번 잰 차이(-6~+8%)보다 작다. `MAP_POPULATE`는 +4%와 -1%로 효과가 없었다(실행 52192486864).

**콜을 넘기는 왕복.** 커널 쪽의 일이 1 µs일 때다.

| 방식 | x86_64 | arm64 |
| --- | --- | --- |
| 지금(시그널과 futex) | 10.9 µs(다른 번은 24.7) | 8.5, 8.8 µs |
| 시그널과 `seccomp_unotify`, 같은 프로세서 | 4.2~4.4 | 4.1~4.6 |
| 콜을 바로 알림, 같은 프로세서 | 3.5 | 3.3 |
| 동기 깨우기 없이 | 18.9~22.4 | 14.9~15.6 |

이득은 같은 프로세서에서 이어 도는 데서 온다. 모든 프로세서가 바쁠 때도 느려지지 않았다. Android 17 arm64의 부팅에서 곁에서 자는 커널 스레드를 깨우는 시간은 바쁜 시간의 18.5%와 18.9%였다. Linux 6.6부터 있는 `SECCOMP_USER_NOTIF_FD_SYNC_WAKE_UP`이 필요하다.

**진짜 게스트에서 견준 것 (2026-12-29).** 위의 표는 두 스레드만 있는 작은 시험의 값이다. 같은 러너에서 `develop`과 여섯 번씩 번갈아 잰 가운데 값은 이렇다.

| 재는 것 | arm64, 첫 판(실행 52321917123) | arm64, 고친 판(실행 52334636816) | x86_64, 고친 판 |
| --- | --- | --- | --- |
| `getppid` | 9.60 → 21.09 µs | 7.75 → 4.68 | 11.95 → 11.46 |
| 시그널 하나 | 68.9 → 148.0 | 37.9 → 29.8 | 58.4 → 57.0 |
| 쪽을 붙이고 만지고 떼기 | 51.6 → 147.7 | 34.3 → 25.5 | 45.4 → 45.8 |
| 나눠 쓸 쪽의 첫 터치 | 25.4 → 96.3 | 16.2 → 25.4 | 25.6 → 43.6 |
| fork와 exec 전체 | 3,392 → 3,900 | 2,019 → 2,336 | 3,297 → 3,723 |

첫 판은 어디서나 느렸다. 답을 받은 게스트 스레드가 커널 쪽 스레드와 같은 프로세서에 있으면서, 그 스레드가 잠들기 전에 다시 불러 20 µs를 깬 채 기다린 것으로 본다(추정). 작은 시험에는 깬 채 기다리는 쪽이 없어 보이지 않았다. 고친 판(15fd1962f)은 arm64에서 콜이 빨라졌지만 첫 터치와 프로세스 만들기가 느려졌다. 매핑 스레드가 답하는 부탁까지 새 길로 보냈기 때문으로 보고, 그 부탁은 이전 길로 되돌렸다(2f4038c0e).

**결정.** 첫 터치는 닫는다. 콜을 시그널과 알림으로 넘기는 길은 아직 정하지 않았다. 작은 시험만 보고 이 길로 간다고 적었던 것은 일렀다. 되돌린 판을 다시 견주어, arm64의 어느 줄도 뚜렷이 느리지 않고 콜의 이득이 남을 때만 arm64에 넣는다. 마지막 판단은 Android의 부팅 시간으로 한다. x86_64에서는 이득이 거의 없어 켜지 않는다. 6.6 미만에서는 지금 방식을 둔다. 앞으로 작은 시험의 값은 이득으로 적지 않는다.

## R186. 부팅 시간의 비교에 섞인 멈춤 (2026-12-28)

**질문.** PR 2354는 부팅을 늦췄는가. 가끔 나는 1~3초의 멈춤은 무엇인가.

**방법.** R181과 같은 PC에서 병합 앞(f0de89f3b)과 뒤(c3658c490)를 번갈아 켰다. 이미지는 같고, 시간을 적는 빌드다.

| 켠 순서 | 앞(가운데) | 뒤(가운데) |
| --- | --- | --- |
| 앞을 먼저, 3번 | 24.4초 | 27.4초 |
| 뒤를 먼저, 6번 | 24.8초 | 25.4초 |

**알아낸 것.** 앞의 3초는 순서와 멈춤이 섞인 값이었다. 남은 0.6초가 진짜인지는 이 횟수로 가릴 수 없다.

- 켤 때: 남은 기록의 긴 멈춤 20개 가운데 14개는 시간을 적는 코드가 잠금을 쥔 채 커널에 이름을 묻고 2초까지 기다린 때와 맞는다. 제품에는 없는 코드다. 6개는 설명하지 못했다.
- 끌 때: 커널의 메모리를 돌려주려고 모든 게스트 프로세스에서 떼어내는 동안 프로세서 하나가 인터럽트를 받지 못했다(8795cc558부터). 14번에 2번이었다. 이 일을 호스트의 스레드에 맡긴 판으로는 13번에 한 번도 없었다. 우연히 그럴 확률은 약 13%다.

**결정.** 부팅의 비교는 순서를 바꿔 가며 하고, 멈춤이 섞인 회를 따로 적는다. 두 고침은 병합했다(PR 2359). 이 고침 전의 부팅 값은 2초까지 클 수 있다.

## R187. 재는 코드가 부팅에 더한 시간과, 커널의 조각을 미리 붙이는 길 (2026-12-28)

**질문.** 시간을 적는 빌드의 부팅은 쓰는 빌드와 얼마나 다른가. 게스트 프로세스가 커널의 메모리 조각을 하나씩 찾아 붙이는 대신 미리 붙이면 부팅이 빨라지는가.

**방법.** R181과 같은 PC에서 두 빌드를 번갈아 여섯 번씩 켰다. 이미지는 Android 17 x86_64(2026-12-27)로 같다. 부팅은 가운데 값, CPU는 부팅이 끝날 때까지의 평균이다.

| 견준 것 | 앞 | 뒤 |
| --- | --- | --- |
| 적는 코드를 뺀 것(앞)과 넣은 것(뒤), 8d62af9aa | 20.6초 | 23.3초 |
| 미리 붙이기 없음(앞)과 옆의 조각까지 모두(뒤, 15c6befb3), 앞을 먼저 | 20.2초 | 19.9초 |
| 같은 둘의 CPU, 커널과 앱 프로세스 | 31.6, 74.3초 | 33.4, 72.8초 |
| 미리 붙이기 없음(앞)과 찾은 조각만(뒤, f62f9656e), 뒤를 먼저 | 21.7초 | 21.4초 |
| 같은 둘의 CPU, 커널과 앱 프로세스 | 33.3, 76.7초 | 34.1, 77.5초 |

**알아낸 것.**

- 적는 코드가 부팅에 2.7초(12%)를 더한다. 여섯 번 모두 넣은 쪽이 느렸다. 그래서 이 날 앞의 부팅 값은 쓰는 빌드의 값보다 크다.
- 미리 붙이기의 0.3초는 회마다의 흔들림(2초 안팎)보다 작고, CPU의 합은 줄지 않았다. 붙이는 일은 조각마다 따로라 한 번에 묶을 수 없고, 앱 쪽의 일이 커널 쪽으로 옮겨 갈 뿐이다.

**결정.** 부팅의 앞뒤 비교는 적는 코드를 뺀 빌드로 한다. 적는 빌드는 어디에 쓰였는지를 볼 때만 쓴다. 미리 붙이기는 넣지 않는다. 만든 것은 병합하지 않은 커밋 f62f9656e이고, 가지는 지웠다.

## R188. microG를 시스템 앱으로 둘 때 Android가 따로 하는 일 (2026-12-30)

**질문.** microG를 Google Play와 같은 자리에 시스템 앱으로 두면, 사용자의 앱일 때와 무엇이 달라지고 무엇을 함께 넣어야 하는가.

**방법.** microG 0.3.19.252432의 두 APK(`com.google.android.gms` 252432038, `com.android.vending` 85222538)를 받아 매니페스트와 서명을 읽었다. 플랫폼은 이미지가 쓰는 `frameworks/base`의 두 커밋(Android 16은 45034f0663, Android 17은 94b4c163b7)의 소스를 읽었다. 실행해서 확인한 것은 없다.

**알아낸 것.** 두 버전에서 같다.

- 특권 권한은 GmsCore가 14개(`CHANGE_DEVICE_IDLE_TEMP_WHITELIST`, `UPDATE_APP_OPS_STATS`, `INSTALL_LOCATION_PROVIDER` 등), Companion이 3개(`INSTALL_PACKAGES`, `DELETE_PACKAGES`, `INTERACT_ACROSS_USERS`)를 요청한다. `FAKE_PACKAGE_SIGNATURE`는 플랫폼에 선언이 없어 누구에게도 주어지지 않고, 서명 패치(0017)는 요청했는지만 본다.
- 시스템에 처음 나타난 앱은 런처 아이콘이 있으면 멈춘 상태로 등록된다(`config_stopSystemPackagesByDefault`가 참). 멈춘 앱은 부팅을 듣지 못하므로, `initial-package-state`로 풀지 않으면 사용자가 microG를 열 때까지 푸시가 오지 않는다.
- 시스템 파티션의 APK는 서명을 검증하지 않고 인증서만 읽는다. 그래서 호스트가 v2 서명 전체를 검증해야 한다.
- 시스템 앱의 네이티브 라이브러리는 APK에서 풀지 않는다. microG의 라이브러리는 압축되어 있어, 이미지에 풀어서 넣어야 한다.
- microG는 네트워크, 융합, 지오코더 제공자를 버전 2로 선언한다. 시스템 앱이 되면 `config_enableFusedLocationOverlay`가 참인 동안 융합 제공자가 플랫폼의 것(버전 0)에서 microG의 것으로 바뀐다. 네트워크와 지오코더는 이미지가 이미 막고 있었다.
- 같은 서명의 사용자 앱이 `/data`에 있으면, 시스템의 것이 더 새로울 때는 그것으로 바꾸고 아니면 `/data`의 것을 시스템 앱의 업데이트로 삼는다. 둘 다 데이터는 남는다. 서명이 다른 시스템 앱으로 한 번에 바뀌면 앞 앱의 데이터를 그대로 물려받으므로, Google Play와 microG 사이에는 둘 다 없는 시작이 한 번 있어야 한다.
- 시스템 앱이 사라지면 데이터가 지워지지만, `/data`에 업데이트가 있으면 특권 없는 사용자 앱으로 남는다.
- microG의 푸시 연결은 `com.google.android.gms:persistent` 프로세스에 있다. 이름의 가운데가 Google의 것(`.persistent`)과 달라, 에이전트의 남길 프로세스 목록에 없었다.

**결정.** Google Play의 추가 구성 요소 자리를 그대로 쓰고, 허용 목록과 `sysconfig`, 기본 권한을 이미지를 만들 때 함께 만든다. 융합 제공자는 플랫폼의 것으로 고정하고 Google Play가 있을 때만 푼다. 다른 쪽으로 바꾸는 일은 제거, 다시 시작, 설치의 차례로만 한다.
