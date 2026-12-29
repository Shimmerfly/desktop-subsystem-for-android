<div align="center">

<img src="../../.github/assets/dsa-logo.png" width="112" height="112" alt="DSA 로고">

# Desktop Subsystem for Android™

**Android 앱을 진짜 데스크톱 창으로, 오픈 소스로.**

[![Test](https://github.com/thisisthepy/desktop-subsystem-for-android/actions/workflows/test.yml/badge.svg?branch=develop)](https://github.com/thisisthepy/desktop-subsystem-for-android/actions/workflows/test.yml)
[![Installer test](https://github.com/thisisthepy/desktop-subsystem-for-android/actions/workflows/test-installer.yml/badge.svg?branch=develop)](https://github.com/thisisthepy/desktop-subsystem-for-android/actions/workflows/test-installer.yml)
[![Image test](https://github.com/thisisthepy/desktop-subsystem-for-android/actions/workflows/test-image.yml/badge.svg?branch=develop)](https://github.com/thisisthepy/desktop-subsystem-for-android/actions/workflows/test-image.yml)
[![Kernel test](https://github.com/thisisthepy/desktop-subsystem-for-android/actions/workflows/test-kernel.yml/badge.svg?branch=develop)](https://github.com/thisisthepy/desktop-subsystem-for-android/actions/workflows/test-kernel.yml)
[![Release](https://img.shields.io/github/v/release/thisisthepy/desktop-subsystem-for-android?sort=semver)](https://github.com/thisisthepy/desktop-subsystem-for-android/releases/latest)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](https://github.com/thisisthepy/desktop-subsystem-for-android/blob/main/LICENSE)

[English](../../README.md) · **한국어** · [日本語](README_ja.md) · [简体中文](README_zh-CN.md) · [繁體中文](README_zh-TW.md) · [Español](README_es.md) · [Français](README_fr.md) · [Deutsch](README_de.md) · [Português (Brasil)](README_pt-BR.md) · [Русский](README_ru.md) · [Italiano](README_it.md) · [Tiếng Việt](README_vi.md) · [Bahasa Indonesia](README_id.md) · [Türkçe](README_tr.md)

</div>

> DSA는 독립 오픈 소스 프로젝트입니다. Microsoft나 Google과 제휴하거나 그들의 보증, 후원을
> 받지 않습니다. Android는 Google LLC의 상표입니다. Windows는 Microsoft 그룹의 상표입니다.

## 무엇인가

<p align="center">
  <img src="../../.github/assets/dsa-concept.png" alt="DSA 컨셉 이미지: Windows 데스크톱에서 각자의 창으로 열린 Android 앱" width="860"><br>
  <sub>DSA 컨셉 이미지</sub>
</p>

DSA는 Android 앱을 데스크톱에서 실행하고, Android 태스크마다 네이티브 데스크톱 창을
하나씩 보여 줍니다. 앱마다 작업 표시줄 단추, 시작 메뉴 항목, 알림, 설치된 앱 목록의 항목이
따로 있습니다. Microsoft가 2025년 3월 5일에 지원을 끝낸 Windows Subsystem for Android(WSA)와
같습니다. DSA는 모든 부분이 오픈 소스이므로 누구나 이어 갈 수 있습니다.

**상태.** DSA는 Windows 11의 x64 PC와 ARM64 PC에서 동작합니다. 다른 호스트는 진행 중입니다
([지원 플랫폼](#지원-플랫폼) 참고).

**DSA 1.0이 나왔습니다.** 첫 정식 릴리스로, Android 앱이 다시 Windows 데스크톱에서
열립니다. [출시 영상 보기](https://www.youtube.com/watch?v=4VgRY6QKiwM).

## 지원 플랫폼

| 호스트 | 상태 |
|---|---|
| Windows 11, x64 | `DSA-v<version>-win-x64-setup.exe`. 커널이 `dsa-kernel.exe`로 돌고, Android 프로세스마다 WHP 격리 칸이 붙습니다 |
| Windows 11, ARM64 | `DSA-v<version>-win-arm64-setup.exe`. Android도 ARM64이므로 ARM 앱이 번역 없이 실행됩니다 |
| Linux (x64, ARM64) | 진행 중이며 아직 배포하지 않았습니다. 게스트 커널이 호출마다 검사하고 대부분을 호스트 커널로 통과시킵니다 |
| macOS (Apple silicon) | 진행 중이며 아직 배포하지 않았습니다. Android 프로세스마다 Hypervisor.framework 격리 칸이 붙습니다 |
| Android | 계획되어 있으며 아직 배포하지 않았습니다. Linux처럼 게스트 커널이 호출마다 검사하고 대부분을 호스트 커널로 통과시킵니다 |
| 웹 브라우저(WASM) | 계획되어 있으며 아직 배포하지 않았습니다. 커널을 WebAssembly로 빌드합니다 |

### Android 버전

DSA는 가장 새로운 Android 메이저 버전 두 개를 지원합니다. 지금은 Android 16과 Android
17입니다. 한 버전은 두 단계 새로운 메이저가 나오면 지원이 끝나므로, Android 16은 Android 18이
출시될 때까지 지원합니다. 이미지 업데이터는 사용자를 지원되는 버전으로 옮기며, 더 낮은
메이저로는 스스로 옮기지 않습니다. 지원되는 두 버전 가운데 하나를 DSA 설정이나
`dsa android use`로 고를 수 있습니다. 더 오래된 버전으로 옮기면 Android 데이터가 지워집니다.
Android가 더 새 버전이 쓴 데이터를 읽지 못하기 때문입니다.

<p align="center">
  <img src="../../.github/assets/android-support.svg" alt="DSA가 지원하는 Android 버전의 타임라인: Android 16과 17은 2026년 10월 DSA 0.1.0부터, Android 18과 19는 2027년과 2028년 예정" width="860">
</p>

오늘 이후의 날짜는 출시가 아니라 예정일입니다.

## 아키텍처

<p align="center">
  <img src="../../.github/assets/dsa-architecture.svg" alt="DSA 아키텍처: 격리 칸 안의 Android 프로세스, 호스트 프로세스 하나로 도는 진짜 Linux 커널, HAL 뒤에서 호스트 자체 API로 쓰는 장치, Android 태스크마다 호스트 창 하나" width="860">
</p>

## 무엇이 다른가

- **VM이 없습니다.** binder를 넣은 진짜 Linux 커널이 호스트 프로그램 하나로 돕니다.
  Windows에서는 `dsa-kernel.exe`입니다.
- **Android 프로세스마다 호스트 프로세스입니다.** 저마다 격리 칸(Windows는 WHP, macOS는
  Hypervisor.framework)이 있고, 작업 관리자에 자기 메모리와 CPU로 보입니다.
- **메모리는 호스트 메모리입니다.** 고정 메모리도 한도도 없고, 앱을 닫으면 그 메모리를 바로
  돌려줍니다.
- **파일 캐시는 하나입니다.** Android의 파일은 호스트 파일이고, 호스트 자체 캐시에 있습니다.
- **장치는 호스트 자체 API로 씁니다.** 가상 하드웨어는 없습니다.
- **Android 태스크마다 호스트 창 하나**이고, **유휴 상태는 Doze입니다.**

## 설치

**필요한 것:** x64 또는 ARM64 PC의 Windows 11, 그리고 Windows 기능 **가상 머신 플랫폼**이
켜져 있어야 합니다. 설치 프로그램이 이를 확인합니다.

1. [최신 릴리스](https://github.com/thisisthepy/desktop-subsystem-for-android/releases/latest)에서
   `DSA-v<version>-win-x64-setup.exe`를, ARM64 PC라면 `DSA-v<version>-win-arm64-setup.exe`를
   내려받습니다.
2. 실행합니다. 설치 프로그램이 `DsaHost` 서비스, `dsa` 명령, DSA 설정, APK 설치 관리자를
   설치합니다.

제거하면 각 사용자의 Android 데이터를 빼고 DSA가 쓴 것을 모두 지웁니다.

<details>
<summary><b>소스에서 빌드</b></summary>

Rust 크레이트는 `subsystems/dsa/`의 워크스페이스 하나입니다.

```
cd subsystems/dsa
cargo test --workspace
cargo build -p dsa-host-windows --release
```

다른 부분은 각자 옆에 설명된 빌드가 있습니다.

- 설치 프로그램: `subsystems/dsa/host/platform/windows/installer/README.md`
- Windows 호스트: `subsystems/dsa/host/platform/windows/README.md`
- 게스트 커널: `dsa/kernel/`
- Android 이미지와 게스트 구성 요소: `subsystems/dsa/guest/`
- 그래픽 경로: `subsystems/dsa/graphics/`(게스트 드라이버)와 `dsx/hal/graphics/`(호스트 렌더러와 둘이 함께 쓰는 헤더)

상위 프로젝트(AOSP, gfxstream, 커널)는 저장소에 넣지 않습니다. 스크립트가 고정된 리비전을
받아 이 저장소의 패치를 적용합니다. Python 도구는 `uv run`으로 실행합니다.

</details>

## 업데이트와 릴리스 채널

DSA는 자신과 Android 이미지를 업데이트합니다. 둘 다 서명되어 있고 적용하기 전에 확인하며,
업데이트는 DSA를 낮은 버전으로 옮기지 않습니다.

- **채널.** **stable**과, 아직 마무리 중인 버전을 위한 **pre-release**가 있습니다. DSA 설정의
  **업데이트** 페이지에서 **Get pre-release versions**로 고릅니다.
- **Android 이미지.** 시작하지 못하는 이미지는 마지막으로 잘 되던 이미지로 바뀝니다.
- 관리자는 **업데이트** 페이지에서 자동 업데이트를 끌 수 있습니다.

## 빠른 시작

시작 메뉴에서 Android 앱을 열거나 `dsa` 명령을 씁니다.

```
dsa status                          # Android 상태와 대기 중인 업데이트
dsa install app.apk                 # APK나 분할 APK 묶음(.xapk, .apks, .apkm) 설치
dsa apps list                       # 설치된 앱
dsa launch com.android.settings     # 앱을 자기 창으로 열기
dsa settings set clipboard off      # 설정 바꾸기(DSA 설정에도 같은 스위치가 있습니다)
dsa logcat -d -b all *:W            # Android 로그, 경고 이상
dsa logs collect -o diag.zip        # 문제 보고에 필요한 모든 것을 zip 하나로
```

인자 없이 `dsa`를 실행하면 모든 명령이 나옵니다. Android 로그는 메모리에만 있고, 누군가
읽는 동안에만 호스트로 흐릅니다. 문제를 보고할 때 `diag.zip`을 첨부해 주세요.

## 제한 사항

- 64비트 앱만 실행됩니다: `arm64-v8a`, 그리고 x64에서는 `x86_64`. 32비트 앱은 실행되지 않습니다.
- Widevine은 L3이므로 보호된 스트림은 표준 화질까지만 재생됩니다. DSA의 Google Play는 Google 인증을 받지 않았습니다.
- Google Play 없이 하는 주소 변환은 번지 단위 주소가 아니라 지역(나라에서 시까지, 한국에서는 구까지)을 알려 줍니다.

## 기능

설치, 앱과 창, APK, 파일, Android 버전, 설정, 메모리, 개발자 모드, 문제 해결, 제거를 차례대로
설명하는 안내서가 [docs/guides/ko](../guides/ko/README.md)에 있습니다.
[소개 페이지](../guides/intro/index.html#ko)는 처음 접하는 분께 프로젝트를 설명합니다.

<details>
<summary><b>창과 입력</b></summary>

- Android 태스크마다 네이티브 창 하나. 앱 모습 그대로 그리고, 작업 표시줄, Alt+Tab,
  작업 관리자에 앱 자신의 프로그램 이름과 아이콘이 보입니다. 화면 전체를 담는 에뮬레이터 틀은
  없습니다.
- 앱의 일부인 제목 표시줄. 앱의 색이 창 맨 위까지 닿고, 그 위에 Windows 11 캡션 단추가
  놓이며, 왼쪽에 앱의 아이콘과 이름이 있습니다. 앱이 뒤로 갈 수 있으면 아이콘이 뒤로 화살표로
  바뀝니다. 스냅 레이아웃, 끌기, 두 번 클릭해 최대화, 창 메뉴(Alt+Space)가 여느 Windows 앱처럼
  동작합니다.
- 창 메뉴에는 **전체 화면**, **새 창**(창 여러 개를 허용하는 앱), **스크린샷**, **화면 비율**,
  **링크 열기 설정**, **앱 정보**가 더해집니다.
- 앱을 다시 만들지 않는 실시간 크기 조정, 그리고 모니터의 작업 영역을 채우는 최대화.
- 동영상 플레이어의 전체 화면 단추처럼 앱이 전체 화면을 요청하면 화면 전체를 채웁니다.
  Alt를 누르면 제목 표시줄이 나타나고, 설정을 켜면 포인터가 위쪽 끝에 닿을 때도 나타납니다(게임을
  가리지 않도록 기본값은 꺼짐). 짧은 동영상 피드처럼 막대만 숨기는 앱은
  창 안에 머뭅니다. 둘 다 DSA 설정에서 모든 앱에 대해, 또는 앱마다 고를 수 있고, F11은 언제나
  전체 화면을 켜고 끕니다.
- 모든 모니터에서 선명한 출력. 앱을 배율이 다른 모니터로 옮기면 창이 그 모니터에 닿는 대로
  새 배율로 다시 그리거나, DSA가 창을 늘이거나 줄입니다. 앱마다 고를 수 있고, 기본으로는 배율
  변화를 직접 처리한다고 밝힌 앱은 다시 그리고 다른 앱은 DSA가 맞춥니다. YouTube처럼 실행 중에
  배율이 바뀌면 깨지는 것으로 알려진 앱은 기본으로 DSA가 맞춥니다.
- 앱의 글자는 Windows 텍스트 크기 설정을 따릅니다.
- 마우스(호버 포함), 열 손가락까지의 터치, 펜(압력, 지우개, 배럴 단추), 모든 자판 배열의
  키보드.
- Windows 텍스트 서비스 프레임워크(TSF)를 통한 텍스트 입력. 한국어를 포함한 Windows 입력기가
  Android 편집기 안에서 바로 조합하고, 후보 창은 커서 옆에 뜹니다. 재변환, 터치 키보드, 음성
  입력(Win+H), 필기, 이모지 패널이 편집기의 실제 텍스트 위에서 동작합니다. Android 키보드
  앱은 없습니다.
- 파일 탐색기와 앱 창 사이에서 양방향으로 파일 끌어 놓기.
- DSA 창이 앞에 있는 동안 Windows 11의 세 손가락, 네 손가락 터치 제스처를 꺼서(기본값은 켬)
  앱이 받게 합니다.
- 앱마다 접근성 트리를 Windows UI Automation에 노출해 화면 읽기 프로그램과 자동화 도구가
  씁니다([UI Automation](#ui-automation), [접근성](#접근성) 참고).

</details>

<details>
<summary><b>셸 통합</b></summary>

- 모든 Android 앱의 시작 메뉴 항목과 Windows 검색(Android가 멈춘 동안에도). 앱은
  설정 > 앱 > 설치된 앱에 나오고 거기서 제거할 수 있습니다.
- 바탕 화면 바로 가기, 그리고 작업 표시줄과 시작 메뉴의 점프 목록에 있는 앱 자체의 바로
  가기(메신저의 새 채팅 등). 앱 이름이 바뀌면 시작 메뉴 항목, 바탕 화면 바로 가기, 작업
  표시줄 고정도 새 이름을 따릅니다.
- Android 알림을 앱마다 이름과 아이콘이 붙은 Windows 알림으로 표시. 누르면 앱이 열리고,
  닫으면 Android에서도 닫힙니다.
- 백그라운드에서 도는 앱은 알림 영역 아이콘으로, 미디어를 재생하는 앱은 미디어 키와 Windows
  미디어 컨트롤로.
- 바탕 화면에 놓는 Android 위젯. 위젯마다 자기 창이 있습니다.
- 양방향 텍스트와 이미지 클립보드, Windows 브라우저로 여는 웹 링크, Android 앱으로 열고 공유하는
  Windows 파일, Android와 공유하는 Windows 폴더.
- 파일 탐색기 탐색 창의 **Android** 아래에 있는 Android 파일. 모든 프로그램이
  `\\dsx\Android`에서 엽니다. WSL의 배포판이 `\\wsl$`에 있는 것과 같습니다.
- 두 번 클릭, 상황에 맞는 메뉴, 창에 파일 끌어 놓기, `dsa install`로 하는 APK 설치. Android가
  시작하기 전에 APK가 무엇인지 보여 주는 창이 뜹니다.
- Android 공유 시트의 "PC에서 공유". 텍스트, 링크, 파일을 근거리 공유를 포함한 Windows 공유
  창으로 넘깁니다.

</details>

<details>
<summary><b>미디어와 장치</b></summary>

- Windows 기본 출력 장치와 입력 장치로 오가는 오디오. 볼륨 믹서에 앱마다 줄이 있습니다.
- Media Foundation으로 호스트 GPU에서 디코딩하는 동영상: H.264, HEVC, VP9, AV1, 최대
  4096x2304. GPU가 디코딩하지 않는 형식은 Android 안에서 소프트웨어로
  디코딩합니다.
- 호스트에서 하는 GPU 렌더링: gfxstream을 통한 Vulkan 원격, 그 위에서 ANGLE을 통한 OpenGL ES.
- 카메라, 마이크, 위치, 센서(가속도계, 자이로스코프, 방향, 조도), 전원. 모두 Windows 개인
  정보 설정과 Android 권한을 함께 거칩니다.
- Android의 네트워크 위치는 Google Play가 있든 없든 호스트가 답합니다. Google Play가 없으면
  주소 변환(`Geocoder`)도 DSA에 함께 들어 있는 행정 경계 데이터로 컴퓨터 안에서 답합니다. 좌표가
  나라, 시도, 시로 바뀌고, 한국에서는 구와 읍면동까지 나옵니다. 서버와 키가 필요 없고 위치가
  컴퓨터 밖으로 나가지 않습니다. 번지 단위 주소와 주소를 좌표로 바꾸는 것은 제공하지 않습니다.
  Google Play가 있으면 Google의 주소 변환이 답합니다.

</details>

<details>
<summary><b>시스템</b></summary>

- 대기 상태는 Android의 Doze입니다. 마지막 Android 창을 닫거나 최소화하고 30초가 지나면
  Android가 Doze로 들어갑니다. CPU가 쉬는 동안에도 알림이 오고, 쓰지 않는 메모리는 Android가
  실행 중일 때도 Windows로 돌아갑니다. 앱을 열면 부팅을 기다리지 않고 바로 깨어납니다.
  Android 일시 정지는 선택 사항이며 기본값은 꺼짐입니다.
- Windows 사용자마다 자기 Android와 데이터 디스크를 자기 프로필에 가집니다.
- `sudo` 같은 루트 권한(기본값은 꺼짐). 관리자가 켜면 앱마다, 그리고 개발자 모드의
  `adb shell`을 묻기로 설정할 수 있습니다. 요청이 오면 앱 자신의 이름과 아이콘으로 Windows
  관리자 확인 창(UAC)이 뜨고, 승인은 15분 동안 유지됩니다. 허용되지 않은 앱에는 `su`가 아예
  보이지 않습니다. 모든 요청은 기록됩니다.
- 앱 데이터를 사용자 폴더에 암호화해 백업(기본값은 꺼짐).
- DSA 설정: 앱과 그 창, 백그라운드 앱, 위젯, 디스플레이와 GPU, 메모리, 네트워크, 기기 정보,
  업데이트, 추가 구성 요소, 루트 권한, adb를 포함한 개발자 모드, Android의 실시간 로그와 진단.
  여기 있는 모든 것은 `dsa` 명령으로도 쓸 수 있습니다.

</details>

<details>
<summary><b>직접 고르는 추가 구성 요소</b></summary>

DSA에는 Google 소프트웨어가 들어 있지 않습니다. 아래 구성 요소는 요청할 때만, DSA가 출처와
약관을 보여 준 뒤 출처에서 내려받아 Android 옆의 추가 구성 요소 디스크에 둡니다. 시스템
이미지는 바뀌지 않으며, 하나하나 DSA 설정이나 명령줄에서 다시 제거할 수 있습니다.

- **Google Play.** `dsa gapps install`이나 DSA 설정의 **고급** > **Google Play**가 내 Android
  버전에 맞는 공개 LiteGapps Core 패키지(Google Play 서비스, Play 스토어, 계정 동기화)를
  내려받습니다. 이 Android는 Google 인증을 받지 않았으므로 Google이 기기 등록을 요구할 수
  있습니다. DSA 설정이 Android ID와 등록할 페이지를 보여 줍니다. Google Play 때문에 Android가
  시작하지 못하는 일은 없습니다. Google 앱은 Google의 약관을 따릅니다.
- **Widevine L3.** `dsa drm widevine install`이나 **고급** > **보호된 콘텐츠**가 내 Android
  버전용 Google Android 에뮬레이터 이미지에서 Google의 Widevine 모듈을 바꾸지 않고
  꺼냅니다(내려받기 약 2GB, Widevine만 남깁니다). 그러면 스트리밍 앱이 보호된 동영상을 재생할
  수 있습니다. 보안 수준 L3에서는 스트리밍 서비스가 표준 화질까지만 보내므로, 고화질은 Windows
  브라우저나 앱으로 보세요.
- **ARM 번역.** x64 PC에서는 ARM 전용 앱이 번역기를 거쳐 실행됩니다. 오픈 소스 번역기
  [Digitalis](https://digitalisx64.github.io/)가 x64 이미지에 함께 들어 있어 처음 시작할 때부터 쓰입니다. Google의
  번역기(`dsa arm-translation fetch google`)나 직접 만든 패키지로 바꿀 수 있습니다. 64비트 ARM
  앱(`arm64-v8a`)만 실행됩니다. ARM64 PC에서는 Android가 ARM 앱을 직접 실행합니다.

**함께 배포하지 않는 것:** Google Play 서비스, 앱 스토어, 그 밖의 Google 바이너리(라이선스상
사용자가 선택할 일입니다), 그리고 Microsoft의 WSA 바이너리.

</details>

<a id="ui-automation"></a>

<details>
<summary><b>UI Automation</b></summary>

DSA는 Android 앱 창 안의 사용자 인터페이스를 Windows 앱이 쓰는 것과 같은 인터페이스인
Windows UI Automation(UIA, UI 자동화)에 노출합니다. 화면 읽기 프로그램, 테스트 도구, 그 밖의
UIA 클라이언트는 Android 앱의 단추, 목록, 텍스트 필드를 그림 한 장이 아니라 창의 요소로 봅니다.

**동작 방식.** 화면 읽기 프로그램이 켜져 있거나 UIA 클라이언트가 포커스 변경을 듣는 동안,
창은 Android 안의 DSA 에이전트에게 그 태스크를 지켜보라고 요청합니다. 에이전트는 그 태스크의
Android 접근성 노드만 읽어 호스트로 보냅니다. 처음에는 트리 전체를, 그다음에는 바뀐 부분을
보내고, 포커스 변경은 바로 보냅니다. 호스트는 트리를 창 프로세스에 두므로, 속성을 읽거나
탐색하는 호출은 모두 Android를 오가지 않고 그 자리에서 답합니다. 다른 UIA 클라이언트에게는 요청할
때 트리를 한 번 읽어 주되 많아야 5초에 한 번입니다. 계속 지켜보면 앱이 끊기기 때문입니다.
클라이언트가 남지 않으면 지켜보기가 멈추고, Android도 노드 읽기를 멈춥니다. UIA 클라이언트를
쓰지 않는 사용자에게는 아무 부담이 없습니다.

**각 요소가 담는 것.**

- **컨트롤 유형**: Android 뷰 클래스와 상태에서 정합니다. 단추, 확인란, 라디오 단추, 편집,
  슬라이더, 진행률 표시줄, 콤보 상자, 목록, 목록 항목, 탭, 메뉴, 이미지, 텍스트,
  문서(`WebView`), 도구 모음, 그룹. Android 스위치는 Toggle 패턴이 있는 단추이고, 제목은
  텍스트입니다.
- **Name**: 콘텐츠 설명, 없으면 텍스트, 그것도 없으면 빈 편집 필드의 힌트. 자기 이름이 없는
  클릭 가능한 요소는 자식들의 이름을 씁니다.
- **AutomationId**: `com.example:id/send` 같은 Android 뷰의 리소스 ID.
- **ClassName**: Android 뷰 클래스. **FrameworkId**는 `Android`입니다.
- **HelpText**(힌트), **ItemStatus**(Android의 상태 설명), **IsEnabled**,
  **IsKeyboardFocusable**, **HasKeyboardFocus**, **IsPassword**, 그리고 화면 좌표의
  **BoundingRectangle**.
- Android가 사용자에게 보이지 않는다고 알리는 요소는 트리에서 빠집니다.
- 비밀번호 필드는 결코 텍스트로 Android 밖에 나가지 않습니다. 글자마다 점(•)으로 옵니다.

**패턴과 Android에서 하는 일.**

| UIA 패턴 | Android 동작 |
|---|---|
| Invoke | `ACTION_CLICK` |
| Value (`SetValue`) | `ACTION_SET_TEXT`. 필드의 텍스트 전체를 바꿉니다 |
| Toggle | `ACTION_CLICK` |
| SelectionItem (`Select`) | `ACTION_SELECT`. 노드에 선택 동작이 없으면 `ACTION_CLICK` |
| Scroll | 페이지 단위의 `ACTION_SCROLL_FORWARD`와 `ACTION_SCROLL_BACKWARD`. 스크롤 비율도 있습니다 |
| `SetFocus` | `ACTION_FOCUS`. 노드가 입력 포커스를 받을 수 없으면 `ACTION_ACCESSIBILITY_FOCUS` |
| Text(편집 필드) | 글자, 단어, 줄 단위의 범위. `Select`는 커서를 옮깁니다 |
| RangeValue(슬라이더) | `ACTION_SET_PROGRESS` |
| ExpandCollapse | `ACTION_EXPAND`와 `ACTION_COLLAPSE` |
| Grid, Table, GridItem, TableItem | 목록과 격자, 그리고 그 항목 |
| ScrollItem | `ACTION_SHOW_ON_SCREEN`. 화면 밖의 항목은 `ACTION_SCROLL_TO_POSITION` |
| 상황에 맞는 메뉴, LegacyIAccessible | 상황에 맞는 메뉴는 `ACTION_LONG_CLICK` |

이 동작은 노드에 바로 전달됩니다. 마우스를 움직이거나 터치를 주입하지 않습니다.

**이벤트.** 창은 포커스 변경(창이 앞에 있는 동안), 자식이 생기거나 사라질 때의 구조 변경,
그리고 이름, 값, 토글 상태, 선택, 사용 가능 상태, 경계 사각형의 속성 변경 이벤트를 냅니다.
이벤트는 클라이언트가 듣는 동안에만 냅니다.

**텍스트 입력.** `SetValue`는 필드의 텍스트를 한 번에 정합니다. 타이핑, 조합, 입력기는 키보드
앞에 앉은 사람의 입력처럼 TSF와 앱의 `InputConnection`을 거칩니다.

**창 자체.** 창의 이름은 앱의 이름입니다. 캡션 단추(최소화, 최대화 또는 복원, 닫기)와 제목
표시줄의 뒤로 화살표는 트리에서 이름이 있는 단추입니다.

**다른 도구에서 쓰기.** Inspect, Accessibility Insights for Windows 같은 도구나 FlaUI 같은
라이브러리 등 어떤 UIA 클라이언트든 쓸 수 있습니다. 앱의 창을 이름으로 찾은 뒤, 요소를
AutomationId, 이름, 컨트롤 유형으로 찾습니다. 요소가 아니라 한 지점을 눌러야 하는 스크립트는
`dsa tap <package> <x> <y>`로 앱의 태스크 안을 누릅니다.

제목에는 제목 수준이 있고, 대화 상자와 팝업은 창이 열림 이벤트를 내는 창입니다. 라이브 영역과
앱의 안내, 토스트는 알림으로 냅니다. 클라이언트가 보는 포커스는 Android의 입력 포커스와 접근성
포커스 가운데 마지막으로 움직인 쪽입니다.

**포커스 이동 추적.** 포커스가 한 번 움직일 때마다 세 단계에서 한 줄씩 기록합니다. 그래서 느리거나
사라진 포커스가 어느 단계에서 멈췄는지 찾을 수 있습니다. 모든 줄은
`accessibility focus trace: task <task>: focus <id>, accessibility focus <id>`로 시작하고,
이어서 단계와 그 단계를 지난 시각을 씁니다. 시각은 그 줄을 기록한 기기의 시계로 잰 1970년 이후의
밀리초입니다.

1. Android 안의 에이전트가 이동을 보낼 때(`the agent sent it at <ms> ms`, 이어서 Android의
   이벤트에서 얼마나 지났는지). Android 로그(태그 `DsaAgent`)에 기록하고, 진단 자료에 넣도록
   메모리에도 보관합니다. Android 로그는 모든 앱이 함께 쓰므로 몇 분이면 덮어써지기 때문입니다.
2. 호스트 서비스가 이동을 넘길 때(`the host service sent it on at <ms> ms`). 컴퓨터의 DSA 데이터
   폴더에 있는 서비스 로그 `dsa-hostd.log`에, 이동이 온 Android의 사용자 ID 뒤에 기록합니다. 이
   폴더는 관리자만 읽을 수 있습니다.
3. 창이 UI Automation의 포커스 이벤트를 낼 때
   (`the window raised UI Automation's focus event at <ms> ms`). `%LOCALAPPDATA%\DSA\logs`의
   `dsa-wm.log`에 기록합니다.

세 줄을 함께 보려면 `dsa logs collect -o diag.zip`을 실행합니다. 자료 안의
`android/focus-trace.txt`에 에이전트의 줄이, `host/dsa-hostd.log`에 서비스의 줄(내 사용자에
관한 줄만)이, `host/dsa-wm.log`에 창의 줄이 있습니다. 각각에서
`accessibility focus trace: task <task>: focus <id>`를 찾아 시각을 맞춰 봅니다. 두 단계의 시각
차이가 그 사이에 이동이 머문 시간입니다.

</details>

<a id="접근성"></a>

<details>
<summary><b>접근성</b></summary>

**화면 읽기 프로그램.** NVDA와 내레이터(Narrator)는 위의 UI Automation 트리로 Android 앱을
읽습니다. 컨트롤에 이름과 역할이 있고, 포커스가 키보드를 따르며, 단추, 스위치, 목록, 텍스트
필드를 마우스 없이 쓸 수 있습니다. JAWS도 같은 트리를 씁니다. 프로젝트에서 아직 확인하지
않았으므로 알려 주시면 반갑겠습니다.

**화면 읽기 프로그램 사용자의 보고 뒤에 바뀐 것.** 이슈
[#744](https://github.com/thisisthepy/desktop-subsystem-for-android/issues/744)에서 빈 곳 세
가지가 나왔습니다. 세 가지 모두 코드가 들어갔고, 화면 읽기 프로그램 사용자가 확인할 때까지
이슈는 열려 있습니다.

- **더 빠른 포커스.** 화면 읽기 프로그램이 듣는 동안 포커스 변경은 Android에서 250~450ms를
  기다리지 않고 바로 Windows로 가며, Android는 바뀐 노드만 읽습니다.
- **접근성 포커스.** Android의 접근성 포커스가 움직이면 포커스 이벤트가 납니다.
- **Text 패턴.** 편집 필드에 Text 패턴이 있습니다. NVDA는 이 패턴으로 글자, 단어, 줄 단위로
  텍스트를 읽고 살펴봅니다.

**DSA 자체의 창.**

- **DSA 설정**은 키보드와 화면 읽기 프로그램으로 쓸 수 있습니다. 탐색, 행, 컨트롤이 이름 있는
  UIA 요소입니다.
- **APK 설치 관리자**는 모든 요소에 이름이 있고, **More** 링크는 UIA로 펼치고 접을 수 있습니다.
- **바탕 화면의 위젯**은 키보드 포커스를 받습니다. Enter, Space, 메뉴 키, Shift+F10으로 위젯의
  메뉴가 열립니다.
- 위젯과 알림 영역 아이콘의 **메뉴**는 키보드로 탐색하는 UIA 메뉴이고, **확인 대화 상자**에는
  선택키와 기본 단추가 있습니다.
- **루트 확인 창**은 Windows 자체의 관리자 확인 창(UAC)입니다.
- 고대비 테마에서는 캡션 단추가 시스템 색을 씁니다.

Linux에서는 호스트가 같은 트리를 AT-SPI로 내보내며, Orca를 위해 글자, 단어, 줄 단위의 텍스트도
제공합니다. Linux는 아직 배포하지 않았습니다. macOS 호스트는 아직 앱 트리를 내보내지 않습니다.

**문제 알리기.** 화면 읽기 프로그램과 그 버전, 앱, 한 일, 들은 것, 기대한 것을 적어
[이슈](https://github.com/thisisthepy/desktop-subsystem-for-android/issues/new)를 올려 주세요.
`dsa logs collect -o diag.zip`으로 만든 진단 묶음이 도움이 됩니다. 질문은
[DSA Discord](https://discord.gg/MtpQnR4eQQ)에서도 받습니다.

</details>

## 형제 프로젝트: Desktop Subsystem for Everything

[Desktop Subsystem for Everything (DSX)](https://github.com/thisisthepy/desktop-subsystem-for-everything)는
DSA가 Android에 하는 일을 다른 운영체제에 합니다. 앱마다 호스트 창 하나로 띄우고, 그 아래에는
그 운영체제의 진짜 커널과 진짜 라이브러리가 있으며, 가상 머신을 쓰지 않습니다. DSX는 설계
단계이고, 아직 나온 릴리스가 없습니다.

| 서브시스템 | 게스트 | 호스트 |
| --- | --- | --- |
| DSL, Desktop Subsystem for Linux | Linux 배포판, 기본은 Ubuntu Server | Windows, macOS, Linux, Android, WASM |
| DSW, Windmill | Microsoft Windows용 앱 | Windows, macOS, Linux, Android |
| DSG, Galápagos | macOS와 iOS용 앱 | Windows, macOS, Linux, Android, WASM |

DSA와 DSX는 코어 하나(`dsx/` 폴더)를 함께 쓰고, 두 저장소가 그 폴더를 똑같이 유지합니다.
Android에 관한 질문, 이슈, 풀 리퀘스트는 이 저장소에서 받고, 다른 게스트에 관한 것은 DSX
저장소에서 받습니다.

## 저장소 구성

| 경로 | 내용 |
|---|---|
| `dsx/protocol/` | 게스트와 호스트의 제어 프로토콜과 코드 생성기 |
| `subsystems/dsa/host/core/` | 플랫폼 중립 호스트 |
| `subsystems/dsa/host/cli/` | `dsa` 명령 |
| `subsystems/dsa/host/platform/windows/` | Windows 호스트, 창 관리자, 설치 프로그램, DSA 설정 |
| `subsystems/dsa/host/platform/linux/`, `macos/`, `unix/` | Linux와 macOS 호스트, 그리고 둘이 공유하는 부분 |
| `dsx/hal/graphics/` | gfxstream에서 시작한 Vulkan 원격의 호스트 쪽 |
| `subsystems/dsa/graphics/` | 게스트 Vulkan 드라이버의 빌드와 그 검사 |
| `subsystems/dsa/guest/` | 에이전트, hwcomposer, HAL 서비스, 이미지 구성 |
| `dsa/kernel/` | 게스트 커널 구성과 빌드 |
| `scripts/tests/` | 저장소 검사 |
| `.github/` | CI 워크플로, 릴리스 스크립트, README 자료 |

## 기여

DSA는 아직 초기이고 안정화 중이라, 고칠 방법을 몰라도 알려 주시는 것 하나하나가 큰 도움이
됩니다.

<p>
  <a href="https://github.com/thisisthepy/desktop-subsystem-for-android/issues/new"><img alt="이슈 올리기" src="https://img.shields.io/badge/GitHub-%EC%9D%B4%EC%8A%88%20%EC%98%AC%EB%A6%AC%EA%B8%B0-24292f?logo=github&amp;logoColor=white"></a>
  <a href="https://discord.gg/MtpQnR4eQQ"><img alt="Discord 참여하기" src="https://img.shields.io/badge/Discord-%EC%B0%B8%EC%97%AC%ED%95%98%EA%B8%B0-5865F2?logo=discord&amp;logoColor=white"></a>
</p>

- **버그를 찾았거나 아이디어가 있나요?** [이슈를 올려 주세요](https://github.com/thisisthepy/desktop-subsystem-for-android/issues/new). 무엇을
  했고 어떻게 되었는지와 함께 Windows 빌드(`winver`), DSA와 Android 버전(`dsa status`)을
  적어 주세요. `dsa logs collect -o diag.zip`으로 만든 진단 묶음이 있으면 원인을 훨씬 빨리
  찾을 수 있습니다.
- **먼저 물어보거나 이야기 나누고 싶나요?** [DSA Discord](https://discord.gg/MtpQnR4eQQ)에 남겨 주세요. 궁금한
  점, 돌려 보려는 앱, 써 본 소감 모두 반갑습니다.
- **변경을 보내 주시나요?** 작업은 `develop` 브랜치에서 하고, 릴리스는 `preview`에서
  준비하며, `main`은 게시된 코드를 보여 줍니다.
  버그 수정 풀 리퀘스트는 `preview`로, 새 기능은 `develop`으로 열어 주세요. 커밋 하나에 논리적 변경 하나, 동작 변경마다
  테스트 하나를 둡니다. 생성된 프로토콜 코드는 손으로 고치지 않습니다. 글에 em 대시를 쓰지
  말아 주세요. 저장소 검사가 거부합니다.
- **일하는 방식.** 세 가지 개발 방법을 함께 씁니다.
  - **SDD(Spec Driven Development)**: 코드보다 요구 사항을 먼저 적고 합의합니다.
  - **TDD(Test Driven Development)**: 실패하는 테스트를 먼저 쓰고, 변경으로 통과시킵니다.
  - **NDD(No-Drift Development)**: 기능 브랜치는 바로 `develop`에 병합하고, 부족한 부분은 새 브랜치에서 고칩니다. 다른 작업을 망가뜨릴 브랜치만 열어 두며, 그동안 `develop`을 계속 병합해 받아들입니다.

## 라이선스

[Apache-2.0](https://github.com/thisisthepy/desktop-subsystem-for-android/blob/main/LICENSE).
함께 배포하는 서드파티 구성 요소는 각자의 라이선스를 따르며, 설치 프로그램에 목록이 있습니다.

Windows에서는 설치 프로그램이 WinFsp를 설치합니다. WinFsp는 Android 파일을 `\\dsx\Android`에
보입니다. WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos
([github.com/winfsp/winfsp](https://github.com/winfsp/winfsp)).

## 상표

Android는 Google LLC의 상표입니다. Microsoft와 Windows는 Microsoft 그룹의 상표입니다. Linux는
미국과 그 밖의 나라에서 Linus Torvalds의 등록 상표입니다. Apple, macOS, iOS는 미국과 그 밖의
나라에 등록된 Apple Inc.의 상표입니다. iOS는 미국과 그 밖의 나라에서 Cisco의 상표 또는 등록
상표이며 라이선스를 받아 사용합니다. Ubuntu는 Canonical Ltd.의 등록 상표입니다. DSA는 이들 중
누구와도 제휴하거나 보증, 후원을 받지 않습니다.

Android 로봇은 Google이 만들어 공유한 저작물을 복제하거나 수정한 것이며, 크리에이티브 커먼즈
3.0 저작자표시 라이선스에 설명된 조건에 따라 사용합니다. 원문: The Android robot is reproduced
or modified from work created and shared by Google and used according to terms described in the
Creative Commons 3.0 Attribution License.

## 스타 추이

<a href="https://www.star-history.com/#thisisthepy/desktop-subsystem-for-android&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-android&type=Date&theme=dark" />
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-android&type=Date" />
    <img alt="thisisthepy/desktop-subsystem-for-android의 스타 추이" src="https://api.star-history.com/svg?repos=thisisthepy/desktop-subsystem-for-android&type=Date" width="720" />
  </picture>
</a>
