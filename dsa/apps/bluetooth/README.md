# Bluetooth (AOSP Bluetooth module's app)

Upstream: `platform/packages/modules/Bluetooth`, at the commit each image's AOSP build was made
from (one pin per Android version in `../apps.json`). The app (`com.android.bluetooth`) is the
Java and Kotlin half of Android's Bluetooth stack; it lives in the Bluetooth APEX
(`com.android.bt`), beside the stack's native library, which DSA does not change. It builds only
in an Android tree, on the Framework build's system screens runner: the job builds the APK target
that `apk_patterns` names, and `make-image.py` puts it into the APEX's payload in place of the
published APK and packs the APEX again, which signing then signs with the image's keys.

Its source differs between Android 16 (the GATT server in `gatt/GattService.java`) and Android 17
(`gatt/GattServerManager.kt`), so its patches are kept per version, in `patches/android16/` and
`patches/android17/`. Each pair makes the same change.

Both patches add `btservice/DsaHostLink.java`, which speaks to the guest's Bluetooth HAL (DSA's
virtual controller) over the vendor-specific HCI commands and events the stack already carries to
its controller. Nothing new crosses a process boundary, and no other app or permission is
involved.

`0001-hand-the-gatt-servers-database-to-the-controller.patch`:

- The adapter service starts the link once its vendor-specific channel is up.
- Each service an app adds to its GATT server goes to the controller as the stack adds it, with
  the stack's own handles: vendor command OCF `0x3A0`, first octet `0x01` (a part of a service)
  or `0x02` (its last part), then up to eleven elements of 22 octets each (type, handle,
  properties, permissions, UUID). Each service the stack deletes goes as `0x03` and its first
  handle. The host publishes the database at once, whether or not the app advertises, as a
  phone's controller serves it to any central that connects, and nothing has to connect to the
  stack to read it.

`0002-show-the-hosts-connected-audio-devices-as-connected.patch`:

- The controller lists the audio devices the host has connected, and their profiles (A2DP,
  headset), in vendor event `0xA0`.
- Apps see those devices connected over A2DP and the headset profile: the profiles'
  `getConnectedDevices`, `getDevicesMatchingConnectionStates` and `getConnectionState`, the
  adapter's `getProfileConnectionState`, and each profile's `ACTION_CONNECTION_STATE_CHANGED` as
  the adapter turns on or off and as the host's devices come and go. A headphone maker's app finds
  its device as on a phone.
- Only what apps ask is changed. The profiles' state machines, the active device and the audio
  routing never hear of these devices, so Android sends no audio to them: the host plays to its
  headphones itself.
