# guest/sensors

`dsa-sensors` is the guest's sensors HAL (`android.hardware.sensors`, version 2,
`ISensors/default`). It shows the host computer's motion, light and environment sensors to
Android:

| Host sensor | Android sensor | Units |
|---|---|---|
| Accelerometer | `TYPE_ACCELEROMETER` | m/s^2 |
| Gyrometer | `TYPE_GYROSCOPE` | rad/s |
| Orientation sensor | `TYPE_ROTATION_VECTOR` | unit quaternion |
| Orientation sensor | `TYPE_ORIENTATION` | azimuth, pitch and roll in degrees |
| Light sensor | `TYPE_LIGHT` | lux |
| Magnetometer | `TYPE_MAGNETIC_FIELD` | µT, with the host's calibration as the accuracy |
| Barometer | `TYPE_PRESSURE` | hPa |
| Proximity sensor | `TYPE_PROXIMITY` (wake-up) | cm; the sensor's range when nothing is near |
| Hinge angle sensor | `TYPE_HINGE_ANGLE` (wake-up) | degrees |

A sensor the computer does not have, or that the host may not read, is not in the list, so
apps see the computer as it is.

Android derives the rest from these. With a magnetometer and an accelerometer, its sensor
service adds the geomagnetic rotation vector, and with a gyroscope too the rotation vector
when the host lends none, so a map app knows where north is. The host's own orientation
sensor fuses the host's magnetometer on the host.

The legacy `TYPE_ORIENTATION`, which old compass apps still ask for, comes from the HAL
whenever the host lends its orientation sensor. Android's sensor service makes that sensor
itself only from a gyroscope, an accelerometer and a magnetometer, and hides its own from apps
when the HAL has a rotation vector, so without the HAL's those apps would find none. The HAL
computes it from the same reading as the rotation vector, with the formula the service uses
for its own, and the host's sensor runs while either is on, at the faster rate. Uncalibrated magnetic field values are not
offered: the hosts give only calibrated ones, and Android's fusion uses those.

The proximity and hinge angle sensors are wake-up sensors, because Android's
`SensorManager.getDefaultSensor` gives apps only the wake-up sensor of those two types. While
one of their events waits for the framework, the HAL holds a wake lock
(`dsa-sensors-wakeup`); a thread that sleeps on the framework's wake lock queue lets it go
once the framework says it has handled them, or a second after the last one it wrote if the
framework has not (the interface's `WAKE_LOCK_TIMEOUT_SECONDS`), so a framework that never
answers cannot keep the system awake. That thread runs only when the host lends one of the
two, and it sleeps with a deadline only while such an event waits.

## How a reading travels

1. When it starts, the HAL connects to the host's sensor port (vsock 5580), which the host's
   window manager serves, and reads the host's sensor list. The framework asks for the list
   once a boot, so the HAL waits up to 20 s for the host before it registers.
2. When an app listens to a sensor, the framework turns it on (`activate`) and sets its rate
   (`batch`). The HAL passes both to the host (`SensorActivate`), which starts the sensor.
   The host runs a sensor only while the framework has it on, and stops every sensor when
   the connection ends.
3. The host converts each reading to Android's units and to the axes of the host's screen
   as the user holds it (the guest's display never turns; the host turns each window with
   its desktop), and sends each reading as it arrives, together with any that arrived with it
   (`SensorReadings`); nothing is sent while no sensor gives a reading. The HAL stamps the
   readings on the guest's boot clock, keeping their spacing on the host's, and writes them
   into the framework's event queue.

The event queue is a fast message queue the framework makes and hands over in `initialize`.
libfmq is not in the NDK, so `src/event_queue.cpp` writes it directly: the read and write
counters, the ring of events and the event flag the framework waits on.

When the host's window manager restarts, the HAL connects again and asks for the sensors the
framework still has on. While the connection is open nothing wakes on a timer: readings come
only while a sensor is on. While the window manager is not there, the HAL waits for the host's
word that it listens on a device port again (`dsa/guest/device_ports`), and only then tries its
port: no timer. Direct channels and data injection are not offered: the framework
falls back to the event queue.

## Building and testing

- `build.sh [scratch] [out]` fetches the pinned sources and builds `dsa-sensors` with the NDK.
- `test.sh` builds and runs the rules on the build machine: the sensor port's messages
  against the protocol vectors, the Android sensors the host's become, the requests to the
  host, the events readings become and the writes into the event queue.

`make-image.py --sensors <out>/dsa-sensors` installs it with its init script and VINTF
fragment, in the vendor sensors domain (`hal_sensors_default`), in place of Cuttlefish's
sensors HAL. `sepolicy/sensors.cil` lets it reach the host's sensor port and use the event
queue and the wake lock queue the framework's sensor service hands it, which are memfds of
system_server's; `check-image.py` checks both rules.
