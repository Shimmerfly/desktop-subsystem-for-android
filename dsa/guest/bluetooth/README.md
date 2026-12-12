# guest/bluetooth

`dsa-bluetooth` is the guest's Bluetooth HAL (`android.hardware.bluetooth`, version 1). It is
a virtual controller: it answers Android's Bluetooth stack over HCI itself, and turns what the
stack asks of the radio into control messages, which the host does with its own Bluetooth.
The host's adapter is never handed to the guest, so the host and its other Bluetooth devices
keep it. It takes the place of Cuttlefish's Bluetooth HAL, which the image does not carry, and
reaches the host through `dsa-channeld`'s binder service with the client the GNSS, power and
health HALs share (`dsa/guest/channel_link/`). The service
manager tells it each time that service is registered (`AServiceManager_registerForServiceNotifications`),
at once if the daemon is up and again each time init starts the daemon, and it subscribes then.
It hears the daemon's death through `linkToDeath`. Nothing looks for the daemon on a timer.

## What an app sees

- `BluetoothAdapter.getDefaultAdapter()` is an adapter. It is on while an app uses Bluetooth
  and the host's Bluetooth is on; it is off when the host's Bluetooth is off, absent, or denied
  to desktop apps in the host's privacy settings. An app uses Bluetooth as on a phone: with a
  window open, from a foreground service or a JobScheduler job without one, through a
  `CompanionDeviceManager` association, or through what the stack holds for it (a background
  scan with a `PendingIntent`, a connection it keeps or waits for, an advertisement).
- The devices paired with the host are Android's bonded devices. A device the host is
  connected to (a pair of headphones, say) connects in Android as the device would to a phone.
  Its sound stays on the host's output: A2DP, HFP and the other audio profiles stay with the
  host, and the controller has no SCO or ISO.
- A low energy scan finds what the host hears, with each advertisement's own data and signal.
  An app connects, reads, writes and subscribes to notifications and indications through
  Android's GATT API, as with a device near a phone.
- BR/EDR device discovery finds what the host finds. An app connects to a device's RFCOMM
  service (`createRfcommSocketToServiceRecord`), and the bytes go both ways unchanged.
- An app that asks to pair (`createBond`) gets one prompt on the host: the host's own dialog
  asks for consent or to compare the device's code, and Windows' prompt asks for a PIN a
  device needs typed in. Android's own pairing then completes without asking again, because
  the agent confirms it for a device the host has just paired.
- An app advertises (`BluetoothLeAdvertiser`, with as many sets as on a phone:
  `isMultipleAdvertisementSupported()` is true while the host can advertise) and serves GATT
  (`BluetoothGattServer`). The host advertises the set and publishes the app's services; a
  central's reads, writes and subscriptions reach the app's callbacks under that central's own
  address, and the app's notifications and indications reach the central.
- What the host cannot do: L2CAP connection-oriented channels over LE
  (`BluetoothDevice.createL2capChannel`, `BluetoothAdapter.listenUsingL2capChannel`) are
  refused, because Windows' Bluetooth API has no L2CAP channels for apps. A device's signal
  strength on a connection (`readRemoteRssi`) is the controller's own answer, because Windows
  reports signal strength only for advertisements. The controller offers only the 1M PHY, so
  `setPreferredPhy` changes nothing, because Windows lets an app read a connection's PHY but
  not choose it.
- An app's `requestConnectionPriority` reaches the host, which asks Windows 11 for
  throughput, balanced or power optimized parameters (`RequestPreferredConnectionParameters`).

Android's runtime permissions (`BLUETOOTH_SCAN`, `BLUETOOTH_CONNECT`) work as on a phone: the
stack checks them before anything reaches the controller.

## How it works

Over each connection the controller plays the remote device's side of what the stack speaks:

- L2CAP signalling opens SDP and RFCOMM channels over BR/EDR, and refuses the others (AVDTP,
  AVRCP, HID), which stay with the host. Over LE it carries ATT, SMP and LE signalling.
- ATT answers from the device's GATT database, which the host read and numbered when it
  connected. Declarations are answered here; values are read and written on the host, a long
  value once, its blobs from what was read. Writing a characteristic's client configuration
  turns its notifications or indications on on the host.
- SMP plays the device's side of LE legacy pairing ("just works") once the host has paired.
- SDP answers from the device's RFCOMM services as the host lists them. The audio profiles'
  services are listed without an RFCOMM channel, so Android's own profiles never take them
  from the host.
- RFCOMM opens each channel as an RFCOMM connection on the host, with credit-based flow
  control towards the stack.
- In the peripheral role the controller plays the remote central instead. The stack's GATT
  server database never crosses HCI by itself, so the image's Bluetooth app
  (`dsa/apps/bluetooth`) hands each service to the controller as the stack adds it, with the
  stack's own handles, and names each one the stack deletes, over a vendor command
  (`DSA_GATT_SERVICE`, OCF `0x3A0`). The controller gives the host the whole database each time
  it changes, and the host publishes it at once, whether or not an app advertises. Nothing
  connects to the stack to learn the database, so apps see only real centrals. Each real
  central's request comes back from the host and is made of the stack over a connection of that
  central's own (`src/peripheral.cpp`).
- That connection is as protected as the central's own connection to the host, so the stack
  grants or refuses an attribute that asks for encryption as a phone would. The host asks a
  central for the protection the stack gives each attribute, and says with each request how the
  central's connection is protected. The controller then encrypts the stack's link as a
  central would: with the key the stack keeps for that central (an LE Long Term Key Request),
  or after pairing with the stack first. It pairs with LE Secure Connections
  (`src/secure_connections.cpp`): numeric comparison for a connection protected from a man in the
  middle, which the agent confirms for a device the host paired, and Just Works otherwise; a
  stack without Secure Connections gets legacy Just Works. The stack hears an Encryption Change
  event, or an Encryption Key Refresh Complete event when an encrypted link takes a new key.
- The cryptography is the platform's BoringSSL (`libcrypto.so`, which every supported image's
  vendor partition carries): AES-128, AES-CMAC, P-256 key pairs and Diffie-Hellman, and every
  key, nonce and random value. Only the pairing functions c1, f4, f5 and f6, which the Core
  specification defines over those, are written here (`src/aes.cpp`,
  `src/secure_connections.cpp`). The tests link OpenSSL's `libcrypto` in its place.
- What names the key the stack keeps for each central (the EDIV and Rand it handed over, and
  how strong the key is) is kept in `/data/vendor/dsa_bluetooth/central-bonds`, not the key
  itself. The HAL stops whenever no app uses Bluetooth while the stack keeps its bonds, so it
  reads the file when it starts and writes it whole whenever a bond is added or forgotten. The
  folder is the `bluetooth` user's (`dsa-bluetooth.rc` makes it) and its label,
  `dsa_bluetooth_data_file`, is the Bluetooth HAL's alone. When the stack no longer keeps a key
  (the device was forgotten), the HAL forgets it too and pairs anew.
- The audio devices the host has connected over BR/EDR (headphones, a headset, a speaker, by
  their Class of Device) are listed to the stack's Bluetooth app in a vendor event
  (`DSA_HOST_AUDIO`, `0xA0`) after each reset and whenever they change, and apps see them
  connected over A2DP and the headset profile. The host keeps their audio.
- A connection the stack waits for (an app's `autoConnect`, the accept list) is asked of the
  host once for each device: the host waits on its own reconnection event until the device
  comes or the stack cancels, so nothing is tried again on a timer.

BR/EDR pairing goes the same way: the host pairs with its own prompt, then the controller
completes secure simple pairing with the stack with a link key of its own, which only this
controller ever checks.

## When it runs

Nothing of Bluetooth runs in the guest while no app uses it:

1. The agent turns Android's adapter on while an app that uses Bluetooth (one granted
   `BLUETOOTH_CONNECT` or `BLUETOOTH_SCAN`, or an older app that declares `BLUETOOTH`) has a
   window open, runs a foreground service of the connected device type without one (the
   activity manager's process observer gives each process's foreground service types; a music
   player's or Google Play services' other services do not count), or has a companion device
   association, or while this HAL says the stack holds something for an app (which is how a
   JobScheduler job holds Bluetooth: a scan, a connection, an advertisement), and the host says
   its radio is on. It goes off 30 seconds after the
   last such use ends. Every one of these comes from Android's own events.
2. While the adapter is off, the Bluetooth app (`com.android.bluetooth`) is not running, and
   neither is this HAL: it is a lazy service, which servicemanager starts when the stack asks
   for it as the adapter turns on, and which exits once the stack lets it go.
3. `dsa-channeld` tells the host what the guest uses (`BluetoothUse`), and the host runs its
   Bluetooth only while something does. When this HAL exits, the host lets go of its scans,
   connections, advertisements and the database it published. It tells the agent too, so the
   agent hears when the stack holds something for an app. An agent that connects hears it at
   once, even when nothing is held, and turns no adapter off before it has: an agent that
   starts again while the stack holds an app's background scan leaves the adapter on. A
   `dsa-channeld` that starts again while this HAL runs (servicemanager has it registered)
   cannot know that yet, so it tells the agent nothing until this HAL has said what the stack
   holds, which it does each time it subscribes, closed or not, or until it dies.
4. While it runs, this HAL sleeps until its next deadline (an unanswered request's time limit,
   the end of a discovery) or until a packet or a host message comes; it wakes on no fixed
   period.

## Measuring the memory it takes

The idle memory must not grow, and the memory while Bluetooth runs is measured and recorded
with the build and the PC it was read on. On an installed build, on the PC:

1. With no app open, wait for Android to settle, then read the guest's memory with
   `dsa memory --json` three times a minute apart, and run
   `adb shell ps -A | grep -i bluetooth`: neither `com.android.bluetooth` nor
   `dsa-bluetooth` is listed.
2. Open an app that uses Bluetooth (a BLE scanner), start a scan, and read the memory the same
   way, and `adb shell dumpsys meminfo com.android.bluetooth` and
   `adb shell showmap $(pidof dsa-bluetooth)` for the two processes' PSS.
3. Close the app, wait a minute, and read it again: it is back to the first reading, and
   neither process is listed.

Compare readings of the same image and the same host only. `scripts/memory-scenario.ps1
-Music <package>` runs the same readings around an app of one's choosing.

## Building and testing

- `build.sh [scratch] [out]` fetches the pinned AIDL definition, binder headers and protobuf
  runtime (`fetch.sh`) and builds the program with the NDK.
- `test.sh` builds and runs the controller's rules on the build machine: its control messages
  against the protocol vectors, the HCI it answers the stack's start with, LE scanning and
  connections, GATT through ATT, pairing, SDP and RFCOMM, the advertising sets and the
  database the stack serves, remote centrals' requests, and the connections the stack waits
  for, against a fake host.
- How it reaches `dsa-channeld` is shared with the GNSS, power and health HALs and lives in
  `dsa/guest/channel_link/`, whose `test.sh` tests it against fake daemons.

`make-image.py --bluetooth-hal <out>` installs it, with its init script, VINTF fragment and
label (`hal_bluetooth_default`), and declares the Bluetooth features again.
`sepolicy/bluetooth.cil` lets it reach the daemon, the service manager tell it the daemon is
registered, and the daemon look it up.

## Checking on a running guest

- With no app open, `adb shell getprop init.svc.vendor.dsa-bluetooth` is `stopped` (or empty
  before its first start).
- Opening a BLE scanner app turns the adapter on; `logcat -s dsa-bluetooth` shows `serving
  android.hardware.bluetooth.IBluetoothHci/default` and `the stack started`, and the window
  manager's log on the host shows `bluetooth: Android uses Bluetooth; the host's runs`.
- Closing the app turns it off again; the window manager's log shows `bluetooth: Android uses
  no Bluetooth; the host's is let go`.
