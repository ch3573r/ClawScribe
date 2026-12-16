//! Audio device names in logs.
//!
//! A device name can identify a person: Bluetooth headsets are often named
//! after their owner. Logs carry the device kind and a short hash of the name
//! instead. The hash is stable across runs and builds, so the lines of one
//! device can still be followed through a log and compared with a name the
//! user reads out from Windows Sound settings, without the log holding it.

/// The kind and hash of a device name, such as `output device 3f9a1c`.
pub fn label(kind: &str, name: impl AsRef<str>) -> String {
    format!("{kind} device {}", name_hash(name))
}

/// Six hex digits of the 32-bit FNV-1a hash of the name.
pub fn name_hash(name: impl AsRef<str>) -> String {
    let mut hash: u32 = 0x811c_9dc5;
    for byte in name.as_ref().as_bytes() {
        hash ^= u32::from(*byte);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    format!("{:06x}", hash & 0x00ff_ffff)
}

/// Labels for a list of names of one kind.
pub fn labels<S: AsRef<str>>(kind: &str, names: &[S]) -> Vec<String> {
    names.iter().map(|name| label(kind, name)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_label_names_the_kind_and_never_the_device() {
        let name = "Headset of A. Person (Synthetic Bluetooth)";
        let label = label("output", name);
        assert!(label.starts_with("output device "));
        assert!(!label.contains("Person"));
        assert!(!label.contains("Headset"));
        assert!(!label.contains("Bluetooth"));
        assert_eq!(label.len(), "output device ".len() + 6);
    }

    #[test]
    fn the_hash_is_stable_and_tells_devices_apart() {
        // Fixed values: the hash must not change between runs or builds.
        assert_eq!(name_hash(""), "1c9dc5");
        assert_eq!(name_hash("Speakers"), name_hash(String::from("Speakers")));
        assert_ne!(name_hash("Speakers"), name_hash("Headphones"));
        assert_eq!(
            labels("microphone", &["Microphone A", "Microphone B"]).len(),
            2
        );
    }
}
