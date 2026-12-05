# device_ports

The word that the host has started listening on one of the guest's device ports (sound,
cameras, sensors, video decoding), shared by the HALs that reach those ports: `dsa-audio`,
`dsa-camera`, `dsa-sensors` and `dsa-codec2`.

A vsock port that starts listening tells nobody. So the host's window manager (Windows) or
device lender (Linux, macOS) tells the service each time it starts listening on a device port,
the service tells `dsa-channeld` with the control protocol's `DevicePortListening`, and the
daemon counts it in the property `vendor.dsa.device_ports`. A HAL reads the count before it
tries its port. When the try fails, it waits for the count to change and tries again then. No
HAL tries its port on a timer, so a HAL whose host is away sleeps until the host is back.

| File | What it is |
|---|---|
| `port_news.h` | `PortNews`, the count a HAL reads and waits on |
| `system_port_news.cpp` | The count read from the property, with bionic's `__system_property_wait` |
| `fake_port_news.h` | A count a test moves by hand, for the HALs' tests off Android |

Each HAL's build compiles `system_port_news.cpp`; its tests use `fake_port_news.h`.
