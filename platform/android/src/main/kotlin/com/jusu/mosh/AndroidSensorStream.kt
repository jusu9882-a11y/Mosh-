package com.jusu.mosh

import android.content.Context
import android.hardware.Sensor
import android.hardware.SensorEvent
import android.hardware.SensorEventListener
import android.hardware.SensorManager
import android.os.Handler
import android.os.HandlerThread
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import java.io.Closeable
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

/**
 * Lifecycle-aware live stream for one real Android hardware sensor.
 *
 * SensorEvent.values are copied before leaving the framework callback. The
 * bounded queue drops its oldest event under backpressure, so consumers see
 * recent readings and memory use cannot grow with a slow consumer.
 */
class AndroidSensorStream(
    context: Context,
    private val lifecycleOwner: LifecycleOwner,
    sensorType: Int,
    samplingPeriodUs: Int = SensorManager.SENSOR_DELAY_NORMAL,
    queueCapacity: Int = DEFAULT_QUEUE_CAPACITY,
    private val onError: (Throwable) -> Unit = {}
) : Closeable, DefaultLifecycleObserver {
    data class Reading(
        val sensorType: Int,
        val sensorName: String,
        val vendor: String,
        val timestampNanos: Long,
        val accuracy: Int,
        val values: FloatArray
    )

    companion object {
        const val DEFAULT_QUEUE_CAPACITY = 64
    }

    private val sensorManager =
        context.applicationContext.getSystemService(Context.SENSOR_SERVICE) as? SensorManager
            ?: throw UnsupportedOperationException("Android SensorManager is unavailable")
    private val sensor: Sensor =
        sensorManager.getDefaultSensor(sensorType)
            ?: throw UnsupportedOperationException("Sensor type $sensorType is not available on this device")
    private val events = ArrayBlockingQueue<Reading>(queueCapacity.also {
        require(it > 0) { "Sensor event queue capacity must be positive" }
    })
    private val dropped = AtomicLong(0)
    private val closed = AtomicBoolean(false)
    private val requested = AtomicBoolean(false)
    private val registered = AtomicBoolean(false)
    private val callbackThread = HandlerThread("MoshSensorStream").apply { start() }
    private val callbackHandler = Handler(callbackThread.looper)
    private val periodUs = samplingPeriodUs.also {
        require(it >= 0) { "Sensor sampling period cannot be negative" }
    }

    private val listener = object : SensorEventListener {
        override fun onSensorChanged(event: SensorEvent) {
            if (closed.get() || !requested.get()) return
            val reading = Reading(
                sensorType = event.sensor.type,
                sensorName = event.sensor.name,
                vendor = event.sensor.vendor,
                timestampNanos = event.timestamp,
                accuracy = event.accuracy,
                values = event.values.copyOf()
            )
            if (events.offer(reading)) return
            events.poll()
            dropped.incrementAndGet()
            events.offer(reading)
        }

        override fun onAccuracyChanged(sensor: Sensor, accuracy: Int) {
            // Accuracy is attached to each subsequent SensorEvent.
        }
    }

    init {
        lifecycleOwner.lifecycle.addObserver(this)
    }

    fun sensorName(): String = sensor.name
    fun sensorType(): Int = sensor.type
    fun isAvailable(): Boolean = !closed.get() && sensorManager.getDefaultSensor(sensor.type) != null
    fun droppedEventCount(): Long = dropped.get()
    fun queuedEventCount(): Int = events.size

    /** Begin delivery now, or automatically when the owner enters STARTED. */
    fun start() {
        check(!closed.get()) { "Sensor stream is closed" }
        requested.set(true)
        if (lifecycleOwner.lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)) {
            register()
        }
    }

    private fun register() {
        if (closed.get() || !requested.get() || !registered.compareAndSet(false, true)) return
        val accepted = try {
            sensorManager.registerListener(listener, sensor, periodUs, callbackHandler)
        } catch (error: Throwable) {
            registered.set(false)
            onError(error)
            return
        }
        if (!accepted) {
            registered.set(false)
            onError(IllegalStateException("Android rejected registration for sensor type ${sensor.type}"))
        }
    }

    private fun unregister() {
        if (registered.compareAndSet(true, false)) {
            sensorManager.unregisterListener(listener, sensor)
        }
    }

    /** Stop receiving events while retaining the stream for a later start. */
    fun stop() {
        requested.set(false)
        unregister()
    }

    /**
     * Wait for one copied reading. Call from a worker thread, never the UI thread.
     * Returns null when the timeout expires.
     */
    @Throws(InterruptedException::class)
    fun poll(timeout: Long, unit: TimeUnit): Reading? {
        require(timeout >= 0) { "Timeout cannot be negative" }
        check(!closed.get()) { "Sensor stream is closed" }
        return events.poll(timeout, unit)
    }

    override fun onStart(owner: LifecycleOwner) {
        register()
    }

    override fun onStop(owner: LifecycleOwner) {
        unregister()
    }

    override fun onDestroy(owner: LifecycleOwner) {
        close()
    }

    override fun close() {
        if (!closed.compareAndSet(false, true)) return
        requested.set(false)
        unregister()
        lifecycleOwner.lifecycle.removeObserver(this)
        events.clear()
        callbackThread.quitSafely()
    }
}
