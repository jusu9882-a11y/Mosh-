package com.jusu.mosh

import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.BatteryManager
import android.os.Build
import android.hardware.Sensor
import android.hardware.SensorManager
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.content.pm.PackageManager
import android.nfc.NfcAdapter
import org.json.JSONArray
import org.json.JSONObject

/**
 * Narrow Android framework adapter used by the Rust JNI backend.
 * Battery data is read from Android system services; no runtime permission
 * is required for these battery properties.
 */
class AndroidDeviceHost(context: Context) {
    private val appContext = context.applicationContext
    private val batteryManager =
        appContext.getSystemService(Context.BATTERY_SERVICE) as? BatteryManager
    private val sensorManager =
        appContext.getSystemService(Context.SENSOR_SERVICE) as? SensorManager
    private val connectivityManager =
        appContext.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
    private val nfcAdapter = NfcAdapter.getDefaultAdapter(appContext)

    fun batterySupported(): Boolean =
        Build.VERSION.SDK_INT >= Build.VERSION_CODES.LOLLIPOP && batteryManager != null

    private fun batteryIntent(): Intent? =
        appContext.registerReceiver(null, IntentFilter(Intent.ACTION_BATTERY_CHANGED))

    fun batteryAvailable(): Boolean {
        val intent = batteryIntent() ?: return false
        return intent.getBooleanExtra(BatteryManager.EXTRA_PRESENT, true) &&
            intent.getIntExtra(BatteryManager.EXTRA_LEVEL, -1) >= 0
    }

    /** Sensor inventory is hardware metadata and does not require a runtime permission. */
    fun sensorsSupported(): Boolean = sensorManager != null

    fun sensorsAvailable(): Boolean =
        sensorManager?.getSensorList(Sensor.TYPE_ALL)?.isNotEmpty() == true

    /** Reports Wi-Fi hardware and whether the active network uses Wi-Fi. */
    fun wifiSupported(): Boolean =
        appContext.packageManager.hasSystemFeature(PackageManager.FEATURE_WIFI)

    fun wifiAvailable(): Boolean {
        val manager = connectivityManager ?: return false
        val network = manager.activeNetwork ?: return false
        val capabilities = manager.getNetworkCapabilities(network) ?: return false
        return capabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)
    }

    /** Reports NFC hardware and whether the adapter is enabled. */
    fun nfcSupported(): Boolean =
        appContext.packageManager.hasSystemFeature(PackageManager.FEATURE_NFC) && nfcAdapter != null

    fun nfcAvailable(): Boolean = nfcAdapter?.isEnabled == true

    fun sensorList(): String {
        val sensors = sensorManager?.getSensorList(Sensor.TYPE_ALL).orEmpty()
            .sortedWith(compareBy<Sensor> { it.type }.thenBy { it.name })
        val result = JSONArray()
        for (sensor in sensors) {
            val item = JSONObject()
            item.put("type", sensor.type)
            item.put("name", sensor.name)
            item.put("vendor", sensor.vendor)
            item.put("version", sensor.version)
            item.put("max_range", sensor.maximumRange.toDouble())
            item.put("resolution", sensor.resolution.toDouble())
            item.put("power_ma", sensor.power.toDouble())
            item.put("wake_up", sensor.isWakeUpSensor)
            result.put(item)
        }
        return result.toString()
    }

    fun batteryData(): String {
        val intent = batteryIntent()
            ?: return "present=false"
        val present = intent.getBooleanExtra(BatteryManager.EXTRA_PRESENT, true)
        if (!present) return "present=false"

        val level = intent.getIntExtra(BatteryManager.EXTRA_LEVEL, -1)
        val scale = intent.getIntExtra(BatteryManager.EXTRA_SCALE, -1)
        val capacity = if (level >= 0 && scale > 0) {
            (level.toDouble() * 100.0 / scale.toDouble()).toString()
        } else {
            ""
        }

        val state = when (intent.getIntExtra(BatteryManager.EXTRA_STATUS, -1)) {
            BatteryManager.BATTERY_STATUS_CHARGING -> "Charging"
            BatteryManager.BATTERY_STATUS_DISCHARGING -> "Discharging"
            BatteryManager.BATTERY_STATUS_FULL -> "Full"
            BatteryManager.BATTERY_STATUS_NOT_CHARGING -> "Not charging"
            else -> ""
        }

        val voltage = intent.getIntExtra(BatteryManager.EXTRA_VOLTAGE, -1)
            .takeIf { it >= 0 }?.toString() ?: ""
        val temperature = intent.getIntExtra(BatteryManager.EXTRA_TEMPERATURE, -1)
            .takeIf { it >= 0 }?.let { (it / 10.0).toString() } ?: ""
        val currentMicroAmps = batteryManager?.getIntProperty(BatteryManager.BATTERY_PROPERTY_CURRENT_NOW)
            ?: Int.MIN_VALUE
        val currentMa = if (currentMicroAmps != Int.MIN_VALUE) {
            (currentMicroAmps / 1000.0).toString()
        } else {
            ""
        }
        val technology = intent.getStringExtra(BatteryManager.EXTRA_TECHNOLOGY).orEmpty()

        return listOf(
            "present=true",
            "capacity_percent=$capacity",
            "state=$state",
            "voltage_mv=$voltage",
            "current_ma=$currentMa",
            "temperature_c=$temperature",
            "technology=$technology"
        ).joinToString(";")
    }
}
