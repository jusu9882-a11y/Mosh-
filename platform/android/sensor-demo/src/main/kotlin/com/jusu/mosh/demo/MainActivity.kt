package com.jusu.mosh.demo

import android.hardware.Sensor
import android.hardware.SensorManager
import android.os.Bundle
import android.widget.LinearLayout
import android.widget.TextView
import androidx.activity.ComponentActivity
import com.jusu.mosh.MoshRuntime
import java.util.Locale
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Installable hardware smoke-test app for the Mosh Android sensor bridge.
 * It reads the real accelerometer and submits each event to the Rust runtime.
 */
class MainActivity : ComponentActivity() {
    private lateinit var runtime: MoshRuntime
    private lateinit var status: TextView
    private val executor = Executors.newSingleThreadExecutor()
    private val polling = AtomicBoolean(false)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        status = TextView(this).apply {
            textSize = 16f
            setPadding(32, 40, 32, 32)
            text = "Starting Mosh sensor test…"
        }
        val layout = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            addView(status)
        }
        setContentView(layout)

        runtime = MoshRuntime(applicationContext)
        try {
            runtime.attachSensorStream(
                lifecycleOwner = this,
                sensorType = Sensor.TYPE_ACCELEROMETER,
                samplingPeriodUs = SensorManager.SENSOR_DELAY_UI,
                queueCapacity = 32
            )
            runtime.startSensorStream()
            status.text = "Mosh ${runtime.version()}\nWaiting for accelerometer readings…"
        } catch (error: Throwable) {
            status.text = "Sensor setup failed: ${error.message}"
        }
    }

    override fun onStart() {
        super.onStart()
        if (!::runtime.isInitialized || polling.getAndSet(true)) return
        executor.execute {
            while (polling.get()) {
                try {
                    val reading = runtime.pollSensorEvent(500, TimeUnit.MILLISECONDS)
                    if (reading != null) {
                        val axes = reading.values.joinToString(
                            prefix = "[",
                            postfix = "]"
                        ) { String.format(Locale.US, "%.3f", it) }
                        val moshOutput = runtime.eval("print(device.sensors.latest())")
                        val message = "Mosh sensor bridge: LIVE\n" +
                            "Sensor: ${reading.sensorName}\n" +
                            "Vendor: ${reading.vendor}\n" +
                            "Type: ${reading.sensorType}\n" +
                            "Timestamp: ${reading.timestampNanos} ns\n" +
                            "Accuracy: ${reading.accuracy}\n" +
                            "X / Y / Z: $axes\n\n" +
                            "Mosh evaluation:\n$moshOutput\n" +
                            "Dropped events: ${runtime.sensorDroppedEventCount()}"
                        runOnUiThread { status.text = message }
                    }
                } catch (error: InterruptedException) {
                    Thread.currentThread().interrupt()
                    break
                } catch (error: Throwable) {
                    runOnUiThread { status.text = "Sensor test failed: ${error.message}" }
                    break
                }
            }
        }
    }

    override fun onStop() {
        polling.set(false)
        runtime.stopSensorStream()
        super.onStop()
    }

    override fun onDestroy() {
        polling.set(false)
        executor.shutdownNow()
        if (::runtime.isInitialized) runtime.close()
        super.onDestroy()
    }
}
