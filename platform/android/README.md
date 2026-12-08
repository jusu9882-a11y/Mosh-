# Android host integration

This directory contains the Kotlin owner wrapper for the Rust Mosh runtime and an Android library module for real Android framework integrations.

## Build the Android host library

Requirements:
- JDK 17
- Android SDK platform 35 and Android build tools
- Gradle 8.11.1 (the CI workflow uses this version)\n- Android NDK 27.2.12479018\n- Rust stable and cargo-ndk

From the repository root:

~~~sh
rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
cargo install cargo-ndk
cd compiler
cargo ndk -t arm64-v8a -t armeabi-v7a -t x86_64 -o ../platform/android/src/main/jniLibs build --release --lib
cd ../platform/android
gradle :mosh-android:assembleDebug
~~~

The library module compiles the Kotlin sources in `src/main/kotlin`, declares CameraX 1.7.0, and packages the Rust `libmoshc.so` libraries for all three configured ABIs. The merged library manifest requests the CAMERA permission and declares camera hardware as optional, so apps without a camera can still install the library.

## Build the Android native Mosh library

Requirements:
- Android NDK installed through Android Studio or the Android command-line tools.
- Rust Android target installed for each ABI being packaged.
- cargo-ndk installed.

The Gradle module packages three ABIs: `arm64-v8a`, `armeabi-v7a`, and `x86_64`. Build all three native libraries before assembling the Android AAR:

~~~sh
rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
cargo install cargo-ndk
cd compiler
cargo ndk -t arm64-v8a -t armeabi-v7a -t x86_64 -o ../platform/android/src/main/jniLibs build --release --lib
~~~

The Gradle module consumes `platform/android/src/main/jniLibs` and fails its pre-build check if any ABI library is missing. The Android CI workflow cross-compiles these native libraries before assembling the AAR.

## Use the Mosh runtime

Include the Android library and the matching native library in your application:

~~~kotlin
MoshRuntime(applicationContext).use { runtime ->
    val resultJson = runtime.eval("device.battery.is_supported()")
}
~~~

`eval` returns the C ABI JSON envelope as a string. Calls on one runtime instance are serialized, and closing the wrapper releases the native runtime handle.

## Attach and consume camera frames

The runtime can own an Activity-scoped CameraX session. Attach it on the Android main thread before the Activity reaches STARTED, then start it. Frame polling must happen on a background worker:

~~~kotlin
private lateinit var mosh: MoshRuntime

override fun onCreate(savedInstanceState: Bundle?) {
    super.onCreate(savedInstanceState)
    val preview = PreviewView(this)
    setContentView(preview)

    mosh = MoshRuntime(applicationContext)
    mosh.attachCamera(
        activity = this,
        lifecycleOwner = this,
        previewView = preview,
        queueCapacity = 3,
        onError = { error ->
            android.util.Log.e("MoshCamera", "Camera error", error)
        }
    )
    mosh.startCamera(CameraXDevice.Lens.BACK)
}

// On a background executor/coroutine:
val frame = mosh.pollCameraFrame(100, TimeUnit.MILLISECONDS)
if (frame != null) {
    // frame.luma is a copied Y (luminance) plane.
    // Use width, height, rotationDegrees, timestampNanos,
    // rowStride and pixelStride when processing its bytes.
    // cameraDroppedFrameCount() reports consumer backpressure.
}

override fun onDestroy() {
    mosh.close() // also detaches and closes CameraX
    super.onDestroy()
}
~~~

Use `detachCamera()` when the host no longer needs camera access but wants to keep the interpreter alive. Reattach with a valid Activity and PreviewView when needed. The queue is bounded, drops its oldest pending frame under backpressure, and reports the number dropped.

## Current implementation boundaries

- Implemented in this Android library: CameraX capability check, runtime CAMERA permission request, back/front lens selection, preview, bounded latest-frame analysis, copied luma-plane delivery, lifecycle pause/restart, explicit close, and a `MoshRuntime` host API to attach/start/poll/detach the camera.
- Camera frames are polled by the Kotlin host, copied through JNI into validated Rust-owned memory (maximum 16 MiB), and exposed to Mosh source through `device.camera.frame()`, `device.camera.latest_frame()`, `device.camera.capture()`, and `device.camera.pixel(x, y)`. Capture methods read the latest frame already delivered by the host; they do not start the Android camera themselves.
- Android framework battery telemetry is available through `AndroidDeviceHost` and the JNI backend.
- The default Rust backend reads Linux/Android procfs/sysfs memory, CPU, and storage telemetry where the process has access.
- SensorManager hardware inventory is implemented through `device.sensors.list()`. Wi-Fi hardware/active-transport status and NFC hardware/enabled status are also exposed. Live sensor event streams, Wi-Fi scanning/connection, Bluetooth, NFC tag operations, GPS, microphone, and other hardware adapters are not implemented yet.
- The Android CI job cross-compiles the Rust runtime for the three packaged ABIs and assembles the Android library AAR. It does not install the AAR on a physical device; camera permissions, BatteryManager telemetry, and native loading still require device-level validation.

### Using camera frames from Mosh source

```mosh
@ The Android host must attach and start CameraX, then poll a frame first.
let frame = device.camera.frame()
let width = frame["width"]
let height = frame["height"]
let center_luma = device.camera.pixel(width / 2, height / 2)
```

`frame()` returns width, height, rotation, timestamp, row/pixel strides, and the owned luminance byte plane as integer values. `pixel(x, y)` reads one luminance sample using the validated row/pixel strides and rejects out-of-range coordinates. Calls fail clearly if no frame has arrived yet. The Android host remains responsible for camera permission, lifecycle, and polling.

Vision helpers operate on the latest Rust-owned luminance frame and respect row/pixel strides:

```mosh
let mask = device.camera.threshold_mask(100)
let binary = mask["mask"] @ flat row-major 0/1 values
let objects = device.camera.regions(100, 20)
for object in objects:
    print(object["x"], object["y"], object["width"], object["height"], object["area"])
```

- `threshold_mask(threshold)` returns a dictionary containing frame width/height, the threshold, and a flat row-major mask. A pixel is foreground only when its luminance is strictly greater than the threshold.
- `regions(threshold, min_area=1)` returns deterministic 4-connected foreground components. Each region reports its top-left `x/y`, bounding-box `width/height`, foreground `area`, and bounding-box center.
- Both operations reject thresholds outside 0–255 and cap analysis at 1,000,000 visible pixels to bound CPU and memory. Reduce camera analysis resolution for larger frames.
- Region bounding boxes are pixel-coordinate measurements, not calibrated physical units. Rotation metadata is preserved in the frame but coordinates currently refer to the delivered luma plane before display-orientation transforms.
