//! Android framework-backed device adapter.
//!
//! The Kotlin host owns Android framework access and exposes narrow callbacks.
//! Rust uses JNI global references and attaches the calling thread for each call.

use std::collections::HashMap;

use jni::objects::{GlobalRef, JObject, JString};
use jni::JavaVM;

use crate::device::{
    BatteryReading, Capability, CpuReading, DeviceBackend, DeviceError, DeviceErrorCode,
    MemoryReading, PermissionState, Platform, SensorInfo, StorageVolume, SysfsBackend,
};

pub struct AndroidBackend {
    vm: JavaVM,
    host: GlobalRef,
    sysfs: SysfsBackend,
}

impl AndroidBackend {
    pub fn new(env: &mut jni::JNIEnv<'_>, host: &JObject<'_>) -> Result<Self, DeviceError> {
        let vm = env.get_java_vm().map_err(|error| jni_error("device.battery", "get_java_vm", error))?;
        let host = env.new_global_ref(host).map_err(|error| jni_error("device.battery", "new_global_ref", error))?;
        Ok(Self { vm, host, sysfs: SysfsBackend::system() })
    }

    fn call_bool(&self, module: &str, method: &str) -> Result<bool, DeviceError> {
        let mut env = self.vm.attach_current_thread()
            .map_err(|error| jni_error(module, method, error))?;
        let value = env.call_method(self.host.as_obj(), method, "()Z", &[])
            .map_err(|error| jni_error(module, method, error))?;
        value.z().map_err(|error| jni_error(module, method, error))
    }

    fn call_string(&self, module: &str, method: &str) -> Result<String, DeviceError> {
        let mut env = self.vm.attach_current_thread()
            .map_err(|error| jni_error(module, method, error))?;
        let value = env.call_method(
            self.host.as_obj(),
            method,
            "()Ljava/lang/String;",
            &[],
        ).map_err(|error| jni_error(module, method, error))?.l()
            .map_err(|error| jni_error(module, method, error))?;
        if value.is_null() {
            return Err(DeviceError::new(
                DeviceErrorCode::NotAvailable,
                module,
                method,
                "Android host returned a null response",
                true,
            ));
        }
        let value = JString::from(value);
        let value: String = env.get_string(&value)
            .map_err(|error| jni_error(module, method, error))?
            .into();
        Ok(value)
    }
}

fn jni_error(module: &str, operation: &str, error: impl std::fmt::Display) -> DeviceError {
    DeviceError::new(
        DeviceErrorCode::OsError,
        module,
        operation,
        format!("Android JNI host callback failed: {error}"),
        true,
    )
}

fn parse_sensor_list(data: &str) -> Result<Vec<SensorInfo>, DeviceError> {
    let json: serde_json::Value = serde_json::from_str(data).map_err(|error| {
        DeviceError::new(DeviceErrorCode::OsError, "device.sensors", "list", format!("Android returned invalid sensor JSON: {error}"), false)
    })?;
    let entries = json.as_array().ok_or_else(|| DeviceError::new(
        DeviceErrorCode::OsError, "device.sensors", "list", "Android sensor inventory must be a JSON array", false
    ))?;
    let mut sensors = Vec::with_capacity(entries.len());
    for entry in entries {
        let field = |name: &str| entry.get(name);
        let sensor_type = field("type").and_then(serde_json::Value::as_i64)
            .and_then(|value| i32::try_from(value).ok())
            .ok_or_else(|| DeviceError::new(DeviceErrorCode::OsError, "device.sensors", "list", "sensor type is missing or out of range", false))?;
        let name = field("name").and_then(serde_json::Value::as_str).filter(|value| !value.is_empty())
            .ok_or_else(|| DeviceError::new(DeviceErrorCode::OsError, "device.sensors", "list", "sensor name is missing", false))?.to_owned();
        let vendor = field("vendor").and_then(serde_json::Value::as_str).unwrap_or("").to_owned();
        let version = field("version").and_then(serde_json::Value::as_i64).and_then(|value| i32::try_from(value).ok()).unwrap_or(0);
        let number = |key: &str| field(key).and_then(serde_json::Value::as_f64).filter(|value| value.is_finite() && *value >= 0.0);
        let max_range = number("max_range").ok_or_else(|| DeviceError::new(DeviceErrorCode::OsError, "device.sensors", "list", "sensor max_range is missing or invalid", false))?;
        let resolution = number("resolution").ok_or_else(|| DeviceError::new(DeviceErrorCode::OsError, "device.sensors", "list", "sensor resolution is missing or invalid", false))?;
        let power_ma = number("power_ma").ok_or_else(|| DeviceError::new(DeviceErrorCode::OsError, "device.sensors", "list", "sensor power_ma is missing or invalid", false))?;
        let wake_up = field("wake_up").and_then(serde_json::Value::as_bool).unwrap_or(false);
        sensors.push(SensorInfo { sensor_type, name, vendor, version, max_range, resolution, power_ma, wake_up });
    }
    Ok(sensors)
}

fn parse_battery_data(data: &str) -> Result<BatteryReading, DeviceError> {
    let fields = data.split(';').filter_map(|field| {
        let (key, value) = field.split_once('=')?;
        Some((key.trim().to_owned(), value.trim().to_owned()))
    }).collect::<HashMap<_, _>>();
    let get = |key: &str| fields.get(key).map(String::as_str);
    let parse_number = |key: &str| get(key).filter(|value| !value.is_empty()).and_then(|value| value.parse::<f64>().ok());
    let present = get("present").map(|value| value == "true").unwrap_or(false);
    let reading = BatteryReading {
        present,
        capacity_percent: parse_number("capacity_percent"),
        state: get("state").filter(|value| !value.is_empty()).map(str::to_owned),
        voltage_mv: parse_number("voltage_mv"),
        current_ma: parse_number("current_ma"),
        temperature_c: parse_number("temperature_c"),
        technology: get("technology").filter(|value| !value.is_empty()).map(str::to_owned),
    };
    if !reading.present {
        return Err(DeviceError::new(
            DeviceErrorCode::NotAvailable,
            "device.battery",
            "read",
            "Android reports that the battery is not present",
            false,
        ));
    }
    if reading.capacity_percent.is_none()
        && reading.state.is_none()
        && reading.voltage_mv.is_none()
        && reading.current_ma.is_none()
        && reading.temperature_c.is_none()
    {
        return Err(DeviceError::new(
            DeviceErrorCode::NotAvailable,
            "device.battery",
            "read",
            "Android did not provide readable battery telemetry",
            true,
        ));
    }
    Ok(reading)
}

impl DeviceBackend for AndroidBackend {
    fn platform(&self) -> Platform {
        Platform::Android
    }

    fn capability(&self, module: &str) -> Capability {
        if matches!(module, "device.sensors" | "device.wifi" | "device.nfc") {
            let (supported_method, available_method, features, limitations): (&str, &str, Vec<&str>, Vec<&str>) = match module {
                "device.sensors" => ("sensorsSupported", "sensorsAvailable",
                    vec!["sensor_inventory", "sensor_type", "vendor", "range", "resolution", "power", "wake_up"],
                    vec!["inventory only; live sensor event streams are not implemented"]),
                "device.wifi" => ("wifiSupported", "wifiAvailable",
                    vec!["hardware_present", "active_wifi_transport"],
                    vec!["reports active Wi-Fi transport only; scanning, joining, and hotspot control are not implemented"]),
                "device.nfc" => ("nfcSupported", "nfcAvailable",
                    vec!["hardware_present", "enabled"],
                    vec!["reports NFC hardware and enabled state only; tag reading and emulation are not implemented"]),
                _ => unreachable!(),
            };
            let supported = self.call_bool(module, supported_method).unwrap_or(false);
            if !supported {
                return Capability::unsupported(module, Platform::Android, format!("Android host does not expose {module}"));
            }
            let available = self.call_bool(module, available_method).unwrap_or(false);
            return Capability {
                module: module.into(), platform: Platform::Android, supported: true, available,
                permission: PermissionState::NotRequired,
                features: features.into_iter().map(str::to_owned).collect(),
                limitations: limitations.into_iter().map(str::to_owned).collect(),
            };
        }
        if module != "device.battery" {
            return self.sysfs.capability(module);
        }
        let supported = self.call_bool("device.battery", "batterySupported").unwrap_or(false);
        if !supported {
            return Capability::unsupported(
                module,
                Platform::Android,
                "Android BatteryManager is not available from the host",
            );
        }
        let available = self.call_bool("device.battery", "batteryAvailable").unwrap_or(false);
        Capability {
            module: module.into(),
            platform: Platform::Android,
            supported: true,
            available,
            permission: PermissionState::NotRequired,
            features: vec![
                "capacity".into(),
                "charging_state".into(),
                "voltage".into(),
                "current".into(),
                "temperature".into(),
                "technology".into(),
            ],
            limitations: Vec::new(),
        }
    }

    fn permission_state(&self, module: &str) -> Result<PermissionState, DeviceError> {
        if matches!(module, "device.sensors" | "device.wifi" | "device.nfc") {
            if !self.capability(module).supported { return Err(DeviceError::unsupported(module, "permission_state")); }
            return Ok(PermissionState::NotRequired);
        }
        if module != "device.battery" {
            return self.sysfs.permission_state(module);
        }
        if !self.capability(module).supported {
            return Err(DeviceError::unsupported(module, "permission_state"));
        }
        Ok(PermissionState::NotRequired)
    }

    fn request_permission(&self, module: &str) -> Result<PermissionState, DeviceError> {
        if matches!(module, "device.sensors" | "device.wifi" | "device.nfc") {
            if !self.capability(module).supported { return Err(DeviceError::unsupported(module, "request_permission")); }
            return Ok(PermissionState::NotRequired);
        }
        if module != "device.battery" {
            return self.sysfs.request_permission(module);
        }
        if !self.capability(module).supported {
            return Err(DeviceError::unsupported(module, "request_permission"));
        }
        Ok(PermissionState::NotRequired)
    }

    fn read_memory(&self) -> Result<MemoryReading, DeviceError> {
        self.sysfs.read_memory()
    }

    fn read_cpu(&self) -> Result<CpuReading, DeviceError> {
        self.sysfs.read_cpu()
    }

    fn read_storage_volumes(&self) -> Result<Vec<StorageVolume>, DeviceError> {
        self.sysfs.read_storage_volumes()
    }

    fn read_sensors(&self) -> Result<Vec<SensorInfo>, DeviceError> {
        if !self.call_bool("device.sensors", "sensorsAvailable")? {
            return Err(DeviceError::new(DeviceErrorCode::NotAvailable, "device.sensors", "list", "Android reports no available hardware sensors", false));
        }
        parse_sensor_list(&self.call_string("device.sensors", "sensorList")?)
    }

    fn read_battery(&self) -> Result<BatteryReading, DeviceError> {
        if !self.call_bool("device.battery", "batteryAvailable")? {
            return Err(DeviceError::new(
                DeviceErrorCode::NotAvailable,
                "device.battery",
                "read",
                "Android battery telemetry is currently unavailable",
                true,
            ));
        }
        parse_battery_data(&self.call_string("device.battery", "batteryData")?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_android_sensor_inventory_and_validates_numeric_metadata() {
        let sensors = parse_sensor_list(r#"[{"type":1,"name":"Accelerometer","vendor":"Example","version":3,"max_range":39.2,"resolution":0.01,"power_ma":0.2,"wake_up":false}]"#).unwrap();
        assert_eq!(sensors.len(), 1);
        assert_eq!(sensors[0].sensor_type, 1);
        assert_eq!(sensors[0].name, "Accelerometer");
        assert_eq!(sensors[0].vendor, "Example");
        assert_eq!(sensors[0].version, 3);
        assert_eq!(sensors[0].max_range, 39.2);
        assert!(!sensors[0].wake_up);
    }

    #[test]
    fn rejects_invalid_android_sensor_inventory() {
        assert!(parse_sensor_list("{}").is_err());
        assert!(parse_sensor_list(r#"[{"type":1,"name":"Accelerometer","max_range":-1,"resolution":0.01,"power_ma":0.2}]"#).is_err());
    }

    #[test]
    fn parses_android_battery_fields_and_optional_values() {
        let reading = parse_battery_data(
            "present=true;capacity_percent=76;state=Charging;voltage_mv=4012;current_ma=525.5;temperature_c=29.8;technology=Li-ion"
        ).unwrap();
        assert_eq!(reading.capacity_percent, Some(76.0));
        assert_eq!(reading.state.as_deref(), Some("Charging"));
        assert_eq!(reading.voltage_mv, Some(4012.0));
        assert_eq!(reading.current_ma, Some(525.5));
        assert_eq!(reading.temperature_c, Some(29.8));
        assert_eq!(reading.technology.as_deref(), Some("Li-ion"));
    }

    #[test]
    fn rejects_android_battery_absence_and_empty_telemetry() {
        assert_eq!(
            parse_battery_data("present=false").unwrap_err().code,
            DeviceErrorCode::NotAvailable
        );
        assert_eq!(
            parse_battery_data("present=true;capacity_percent=").unwrap_err().code,
            DeviceErrorCode::NotAvailable
        );
    }
}
