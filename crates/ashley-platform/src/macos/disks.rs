//! macOS removable disk discovery and ejection.
//!
//! Combines BSD `getfsstat` with `DiskArbitration` (`DADiskCopyDescription` on
//! both the volume and its whole disk) to enumerate mounted external drives,
//! USB flash drives, SD cards, and virtual disk images (`.dmg`, `.iso`,
//! `.sparseimage`, `.sparsebundle`) while excluding internal system disks,
//! hidden `MNT_DONTBROWSE` mounts (such as `/System/Volumes/*`, Time Machine
//! snapshots, and CoreSimulator runtimes), and network shares.
//!
//! Ejection delegates to `/usr/sbin/diskutil eject`, which resolves APFS
//! synthesized containers back to their physical store or backing disk image
//! and unmounts and detaches the device cleanly.

use std::collections::HashSet;
use std::ffi::{CStr, CString, c_char, c_void};
use std::fmt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::ptr::{self, NonNull};

use ashley_core::{AliasLanguages, IndexRecord, ItemKind, ItemPayload, LocalizedAliases};
use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};

use crate::macos::apps::system_preferred_languages;

const MNT_LOCAL_FLAG: u32 = libc::MNT_LOCAL as u32;
const MNT_DONTBROWSE_FLAG: u32 = libc::MNT_DONTBROWSE as u32;

#[link(name = "DiskArbitration", kind = "framework")]
unsafe extern "C" {
	static kDADiskDescriptionVolumeNameKey: &'static CFString;
	static kDADiskDescriptionVolumeNetworkKey: &'static CFString;
	static kDADiskDescriptionMediaEjectableKey: &'static CFString;
	static kDADiskDescriptionMediaRemovableKey: &'static CFString;
	static kDADiskDescriptionMediaSizeKey: &'static CFString;
	static kDADiskDescriptionMediaNameKey: &'static CFString;
	static kDADiskDescriptionDeviceInternalKey: &'static CFString;
	static kDADiskDescriptionDeviceProtocolKey: &'static CFString;
	static kDADiskDescriptionDeviceModelKey: &'static CFString;
	static kDADiskDescriptionDeviceVendorKey: &'static CFString;

	fn DASessionCreate(allocator: *const c_void) -> Option<NonNull<CFType>>;
	fn DADiskCreateFromBSDName(
		allocator: *const c_void,
		session: &CFType,
		name: *const c_char,
	) -> Option<NonNull<CFType>>;
	fn DADiskCopyWholeDisk(disk: &CFType) -> Option<NonNull<CFType>>;
	fn DADiskCopyDescription(disk: &CFType) -> Option<NonNull<CFDictionary>>;
	fn DADiskGetBSDName(disk: &CFType) -> *const c_char;
}

/// Errors returned when ejecting one or more disks on macOS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiskEjectError {
	/// Refused to eject an empty or protected system mount point.
	Refused(String),
	/// `diskutil eject` failed to execute or returned a non-zero exit status.
	CommandFailed(String),
}

impl fmt::Display for DiskEjectError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Refused(target) => write!(f, "refused to eject protected volume: {target}"),
			Self::CommandFailed(detail) => f.write_str(detail),
		}
	}
}

impl std::error::Error for DiskEjectError {}

/// High-level category of a removable or external disk device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiskKind {
	DiskImage,
	SdCard,
	UsbDrive,
	ExternalDrive,
	RemovableDrive,
}

impl DiskKind {
	fn label(self) -> &'static str {
		match self {
			Self::DiskImage => "Disk Image",
			Self::SdCard => "SD Card",
			Self::UsbDrive => "USB Drive",
			Self::ExternalDrive => "External Drive",
			Self::RemovableDrive => "Removable Disk",
		}
	}
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MountedFs {
	mount_point: String,
	bsd_device: String,
	flags: u32,
	capacity_bytes: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct DiskProperties {
	volume_name: Option<String>,
	is_network: bool,
	is_internal: Option<bool>,
	is_removable: bool,
	is_ejectable: bool,
	protocol: Option<String>,
	model: Option<String>,
	vendor: Option<String>,
	media_name: Option<String>,
	media_size: Option<u64>,
}

impl DiskProperties {
	fn is_disk_image(&self) -> bool {
		matches!(
			self.protocol.as_deref(),
			Some("Disk Image") | Some("Virtual Interface")
		) || self
			.model
			.as_deref()
			.is_some_and(|m| m.eq_ignore_ascii_case("Disk Image"))
			|| self
				.media_name
				.as_deref()
				.is_some_and(|m| m.contains("Disk Image"))
	}
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EjectTarget {
	mount_point: String,
	bsd_name: Option<String>,
	whole_disk: Option<String>,
}

/// Enumerates currently mounted removable disks, external drives, and virtual
/// disk images as [`IndexRecord`] items.
pub fn enumerate_ejectable_disks() -> Vec<IndexRecord> {
	// SAFETY: `DASessionCreate(NULL)` follows the CoreFoundation Create rule.
	let Some(session) =
		(unsafe { DASessionCreate(ptr::null()).map(|raw| CFRetained::from_raw(raw)) })
	else {
		return Vec::new();
	};

	let alias_languages = AliasLanguages::from_preferred_languages(&system_preferred_languages());
	let mut records = Vec::new();
	let mut seen_mounts = HashSet::new();

	for fs in mounted_filesystems() {
		if (fs.flags & MNT_LOCAL_FLAG) == 0 || (fs.flags & MNT_DONTBROWSE_FLAG) != 0 {
			continue;
		}
		if is_excluded_mount_point(&fs.mount_point) {
			continue;
		}
		let Some(bsd_name) = fs.bsd_device.strip_prefix("/dev/") else {
			continue;
		};
		if !bsd_name.starts_with("disk") {
			continue;
		}
		if !seen_mounts.insert(fs.mount_point.clone()) {
			continue;
		}

		let Some((props, whole_disk)) = inspect_disk(&session, bsd_name) else {
			continue;
		};
		if !is_ejectable_disk(&props) {
			continue;
		}

		let kind = classify_disk_kind(&props);
		let title = props
			.volume_name
			.as_deref()
			.map(str::trim)
			.filter(|s| !s.is_empty())
			.map(str::to_owned)
			.or_else(|| {
				Path::new(&fs.mount_point)
					.file_name()
					.and_then(|n| n.to_str())
					.map(str::to_owned)
			})
			.unwrap_or_else(|| fs.mount_point.clone());

		let size_bytes = if fs.capacity_bytes > 0 {
			Some(fs.capacity_bytes)
		} else {
			props.media_size.filter(|&s| s > 0)
		};

		let subtitle = build_disk_subtitle(kind, size_bytes, &fs.mount_point);
		let aliases = build_disk_aliases(&title, kind, &props, bsd_name, alias_languages);

		records.push(IndexRecord {
			id: format!("disk:{}", fs.mount_point),
			kind: ItemKind::Disk,
			title,
			subtitle: Some(subtitle),
			aliases,
			icon_key: format!("volume:{}", fs.mount_point),
			payload: ItemPayload::Disk {
				mount_point: fs.mount_point,
				bsd_name: Some(bsd_name.to_owned()),
				whole_disk,
				kind_label: kind.label().to_owned(),
				size_bytes,
			},
		});
	}

	records.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.id.cmp(&b.id)));
	records
}

/// Ejects a single removable disk, external drive, or virtual disk image.
pub fn eject_disk(mount_point: &str, bsd_name: Option<&str>) -> Result<(), DiskEjectError> {
	let target = if !mount_point.is_empty() {
		if is_excluded_mount_point(mount_point) {
			return Err(DiskEjectError::Refused(mount_point.to_owned()));
		}
		mount_point
	} else if let Some(bsd) = bsd_name.filter(|s| !s.is_empty()) {
		bsd
	} else {
		return Err(DiskEjectError::Refused(String::new()));
	};

	run_diskutil_eject(target)
}

/// Ejects all currently mounted removable drives, external disks, and disk images.
///
/// Deduplicates volumes sharing a whole disk and checks live mount status before
/// each eject so sibling partitions or containers on an already-ejected physical
/// disk are skipped cleanly. Continues past individual failures so one busy
/// volume does not block ejecting other disks.
pub fn eject_all_disks() -> Result<(), DiskEjectError> {
	let disks = enumerate_ejectable_disks();
	let targets = deduplicate_eject_targets(&disks);
	if targets.is_empty() {
		return Ok(());
	}

	let mut errors = Vec::new();
	for target in targets {
		if !target.mount_point.is_empty() && !is_mount_point_mounted(&target.mount_point) {
			continue;
		}
		if let Err(err) = eject_disk(&target.mount_point, target.bsd_name.as_deref()) {
			errors.push(err.to_string());
		}
	}

	if errors.is_empty() {
		Ok(())
	} else {
		Err(DiskEjectError::CommandFailed(errors.join("; ")))
	}
}

fn run_diskutil_eject(target: &str) -> Result<(), DiskEjectError> {
	let output = Command::new("/usr/sbin/diskutil")
		.args(["eject", target])
		.stdin(Stdio::null())
		.output()
		.map_err(|err| DiskEjectError::CommandFailed(format!("failed to run diskutil: {err}")))?;

	if output.status.success() {
		return Ok(());
	}

	let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
	let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
	let detail = if !stderr.is_empty() {
		stderr
	} else if !stdout.is_empty() {
		stdout
	} else {
		format!(
			"diskutil eject {target} exited with status {}",
			output.status
		)
	};
	Err(DiskEjectError::CommandFailed(detail))
}

fn mounted_filesystems() -> Vec<MountedFs> {
	// SAFETY: Passing null buffer queries the number of mounted filesystems.
	let count = unsafe { libc::getfsstat(ptr::null_mut(), 0, libc::MNT_NOWAIT) };
	if count <= 0 {
		return Vec::new();
	}

	let capacity = (count as usize).saturating_add(8);
	let mut buf: Vec<libc::statfs> = Vec::with_capacity(capacity);
	let Ok(bufsize) = libc::c_int::try_from(capacity * std::mem::size_of::<libc::statfs>()) else {
		return Vec::new();
	};

	// SAFETY: `buf` has capacity for `bufsize` bytes of `libc::statfs`.
	let actual = unsafe { libc::getfsstat(buf.as_mut_ptr(), bufsize, libc::MNT_NOWAIT) };
	if actual <= 0 {
		return Vec::new();
	}
	// SAFETY: `getfsstat` wrote `actual` initialized `statfs` structs into `buf`.
	unsafe { buf.set_len((actual as usize).min(capacity)) };

	let mut out = Vec::with_capacity(buf.len());
	for fs in &buf {
		let mount_point = c_char_buf_to_string(&fs.f_mntonname);
		let bsd_device = c_char_buf_to_string(&fs.f_mntfromname);
		if mount_point.is_empty() || bsd_device.is_empty() {
			continue;
		}
		let capacity_bytes = u64::from(fs.f_bsize).saturating_mul(fs.f_blocks);
		out.push(MountedFs {
			mount_point,
			bsd_device,
			flags: fs.f_flags,
			capacity_bytes,
		});
	}
	out
}

fn is_mount_point_mounted(mount_point: &str) -> bool {
	mounted_filesystems()
		.into_iter()
		.any(|fs| fs.mount_point == mount_point)
}

fn c_char_buf_to_string(buf: &[c_char]) -> String {
	let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
	let bytes: Vec<u8> = buf[..len].iter().map(|&b| b as u8).collect();
	String::from_utf8_lossy(&bytes).into_owned()
}

fn inspect_disk(session: &CFType, bsd_name: &str) -> Option<(DiskProperties, Option<String>)> {
	let c_bsd = CString::new(bsd_name).ok()?;
	// SAFETY: `DADiskCreateFromBSDName` follows the CoreFoundation Create rule.
	let disk = unsafe {
		DADiskCreateFromBSDName(ptr::null(), session, c_bsd.as_ptr())
			.map(|raw| CFRetained::from_raw(raw))
	}?;

	// SAFETY: `DADiskCopyDescription` follows the CoreFoundation Copy rule.
	let disk_desc = unsafe { DADiskCopyDescription(&disk).map(|raw| CFRetained::from_raw(raw)) };

	// SAFETY: `DADiskCopyWholeDisk` follows the CoreFoundation Copy rule.
	let whole_disk_ref = unsafe { DADiskCopyWholeDisk(&disk).map(|raw| CFRetained::from_raw(raw)) };
	let whole_disk_name = whole_disk_ref.as_deref().and_then(da_disk_bsd_name);
	let whole_desc = whole_disk_ref
		.as_deref()
		.and_then(|whole| unsafe { DADiskCopyDescription(whole).map(|raw| CFRetained::from_raw(raw)) });

	if disk_desc.is_none() && whole_desc.is_none() {
		return None;
	}

	let (
		k_vol_name,
		k_vol_network,
		k_ejectable,
		k_removable,
		k_media_size,
		k_media_name,
		k_internal,
		k_protocol,
		k_model,
		k_vendor,
	) = unsafe {
		(
			kDADiskDescriptionVolumeNameKey,
			kDADiskDescriptionVolumeNetworkKey,
			kDADiskDescriptionMediaEjectableKey,
			kDADiskDescriptionMediaRemovableKey,
			kDADiskDescriptionMediaSizeKey,
			kDADiskDescriptionMediaNameKey,
			kDADiskDescriptionDeviceInternalKey,
			kDADiskDescriptionDeviceProtocolKey,
			kDADiskDescriptionDeviceModelKey,
			kDADiskDescriptionDeviceVendorKey,
		)
	};

	let d = disk_desc.as_deref();
	let w = whole_desc.as_deref();

	let props = DiskProperties {
		volume_name: dict_string_merged(d, w, k_vol_name),
		is_network: dict_bool_merged(d, w, k_vol_network).unwrap_or(false),
		is_internal: dict_bool_merged(d, w, k_internal),
		is_removable: dict_bool_merged(d, w, k_removable).unwrap_or(false),
		is_ejectable: dict_bool_merged(d, w, k_ejectable).unwrap_or(false),
		protocol: dict_string_merged(d, w, k_protocol),
		model: dict_string_merged(d, w, k_model),
		vendor: dict_string_merged(d, w, k_vendor),
		media_name: dict_string_merged(d, w, k_media_name),
		media_size: dict_u64_merged(d, w, k_media_size),
	};

	Some((props, whole_disk_name))
}

fn da_disk_bsd_name(disk: &CFType) -> Option<String> {
	// SAFETY: `DADiskGetBSDName` returns a borrowed NUL-terminated C string valid for `disk`.
	let ptr = unsafe { DADiskGetBSDName(disk) };
	if ptr.is_null() {
		return None;
	}
	let name = unsafe { CStr::from_ptr(ptr) }
		.to_string_lossy()
		.into_owned();
	(!name.is_empty()).then_some(name)
}

fn cf_dict_get(dict: &CFDictionary, key: &CFString) -> Option<CFRetained<CFType>> {
	let key_ptr: *const CFString = key;
	// SAFETY: `dict` is a CoreFoundation dictionary keyed by `CFString`.
	let raw = unsafe { dict.value(key_ptr.cast()) };
	let ptr = NonNull::new(raw.cast::<CFType>().cast_mut())?;
	Some(unsafe { CFRetained::retain(ptr) })
}

fn dict_bool(dict: &CFDictionary, key: &CFString) -> Option<bool> {
	let val = cf_dict_get(dict, key)?;
	let flag = val.downcast::<CFBoolean>().ok()?;
	Some(flag.as_bool())
}

fn dict_string(dict: &CFDictionary, key: &CFString) -> Option<String> {
	let val = cf_dict_get(dict, key)?;
	let text = val.downcast::<CFString>().ok()?;
	let s = text.to_string();
	let trimmed = s.trim();
	(!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn dict_u64(dict: &CFDictionary, key: &CFString) -> Option<u64> {
	let val = cf_dict_get(dict, key)?;
	let num = val.downcast::<CFNumber>().ok()?;
	num.as_i64().and_then(|v| u64::try_from(v).ok())
}

fn dict_bool_merged(
	primary: Option<&CFDictionary>,
	fallback: Option<&CFDictionary>,
	key: &CFString,
) -> Option<bool> {
	primary
		.and_then(|d| dict_bool(d, key))
		.or_else(|| fallback.and_then(|d| dict_bool(d, key)))
}

fn dict_string_merged(
	primary: Option<&CFDictionary>,
	fallback: Option<&CFDictionary>,
	key: &CFString,
) -> Option<String> {
	primary
		.and_then(|d| dict_string(d, key))
		.or_else(|| fallback.and_then(|d| dict_string(d, key)))
}

fn dict_u64_merged(
	primary: Option<&CFDictionary>,
	fallback: Option<&CFDictionary>,
	key: &CFString,
) -> Option<u64> {
	primary
		.and_then(|d| dict_u64(d, key))
		.or_else(|| fallback.and_then(|d| dict_u64(d, key)))
}

fn is_excluded_mount_point(mount_point: &str) -> bool {
	if mount_point.is_empty()
		|| mount_point == "/"
		|| mount_point == "/dev"
		|| mount_point.starts_with("/dev/")
		|| mount_point == "/System"
		|| mount_point.starts_with("/System/")
		|| mount_point == "/private"
		|| mount_point.starts_with("/private/")
		|| mount_point == "/Library/Developer"
		|| mount_point.starts_with("/Library/Developer/")
	{
		return true;
	}
	if let Some(rest) = mount_point.strip_prefix("/Volumes/")
		&& rest.starts_with('.')
	{
		return true;
	}
	false
}

fn is_ejectable_disk(props: &DiskProperties) -> bool {
	if props.is_network {
		return false;
	}
	props.is_disk_image()
		|| props.is_internal == Some(false)
		|| props.is_removable
		|| props.is_ejectable
}

fn classify_disk_kind(props: &DiskProperties) -> DiskKind {
	if props.is_disk_image() {
		return DiskKind::DiskImage;
	}
	if props.protocol.as_deref() == Some("Secure Digital")
		|| props
			.media_name
			.as_deref()
			.is_some_and(|m| m.contains("SD Card") || m.contains("SDXC"))
	{
		return DiskKind::SdCard;
	}
	if props.protocol.as_deref() == Some("USB") && props.is_removable {
		return DiskKind::UsbDrive;
	}
	if props.is_internal == Some(false) {
		return DiskKind::ExternalDrive;
	}
	DiskKind::RemovableDrive
}

fn build_disk_subtitle(kind: DiskKind, size_bytes: Option<u64>, mount_point: &str) -> String {
	if let Some(bytes) = size_bytes.filter(|&b| b > 0) {
		format!(
			"{} · {} · {}",
			kind.label(),
			format_byte_size(bytes),
			mount_point
		)
	} else {
		format!("{} · {}", kind.label(), mount_point)
	}
}

fn build_disk_aliases(
	title: &str,
	kind: DiskKind,
	props: &DiskProperties,
	bsd_name: &str,
	alias_languages: AliasLanguages,
) -> Vec<String> {
	let mut aliases = Vec::new();
	let mut push_unique = |candidate: &str| {
		let trimmed = candidate.trim();
		if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(title) {
			return;
		}
		if !aliases
			.iter()
			.any(|existing: &String| existing.eq_ignore_ascii_case(trimmed))
		{
			aliases.push(trimmed.to_owned());
		}
	};

	let kind_aliases = match kind {
		DiskKind::DiskImage => LocalizedAliases {
			en: &["Disk Image", "dmg"],
			zh_hans: &["磁盘镜像", "虚拟磁盘", "镜像"],
			zh_hant: &["磁碟映像檔", "磁碟映像", "虛擬磁碟", "映像檔"],
		},
		DiskKind::SdCard => LocalizedAliases {
			en: &["SD Card"],
			zh_hans: &["SD卡", "存储卡", "记忆卡"],
			zh_hant: &["SD卡", "記憶卡", "儲存卡"],
		},
		DiskKind::UsbDrive => LocalizedAliases {
			en: &["USB", "USB Drive"],
			zh_hans: &["U盘", "优盘", "闪存盘", "可移除磁盘"],
			zh_hant: &["隨身碟", "USB 隨身碟", "快閃磁碟", "可移除磁碟"],
		},
		DiskKind::ExternalDrive => LocalizedAliases {
			en: &["External Drive", "External Disk"],
			zh_hans: &["外置硬盘", "移动硬盘", "外部磁盘"],
			zh_hant: &["外接硬碟", "行動硬碟", "外接磁碟"],
		},
		DiskKind::RemovableDrive => LocalizedAliases {
			en: &["Removable Disk"],
			zh_hans: &["可移除磁盘"],
			zh_hant: &["可移除磁碟"],
		},
	};
	for alias in kind_aliases.iter_for(alias_languages) {
		push_unique(alias);
	}

	if let Some(protocol) = props.protocol.as_deref()
		&& !matches!(protocol, "Disk Image" | "Virtual Interface")
	{
		push_unique(protocol);
	}
	if let Some(model) = props.model.as_deref()
		&& !model.eq_ignore_ascii_case("Disk Image")
	{
		push_unique(model);
	}
	if let Some(vendor) = props.vendor.as_deref()
		&& !vendor.eq_ignore_ascii_case("Apple")
	{
		push_unique(vendor);
	}
	push_unique(bsd_name);

	aliases
}

fn format_byte_size(bytes: u64) -> String {
	const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
	if bytes < 1_000 {
		return format!("{bytes} B");
	}
	let mut value = bytes as f64;
	let mut unit_idx = 0usize;
	while value >= 1_000.0 && unit_idx + 1 < UNITS.len() {
		value /= 1_000.0;
		unit_idx += 1;
	}
	if value >= 100.0 {
		format!("{value:.0} {}", UNITS[unit_idx])
	} else {
		format!("{value:.1} {}", UNITS[unit_idx])
	}
}

fn deduplicate_eject_targets(records: &[IndexRecord]) -> Vec<EjectTarget> {
	let mut seen_keys = HashSet::new();
	let mut targets = Vec::new();
	for record in records {
		let ItemPayload::Disk {
			mount_point,
			bsd_name,
			whole_disk,
			..
		} = &record.payload
		else {
			continue;
		};
		let dedup_key = whole_disk
			.as_deref()
			.filter(|s| !s.is_empty())
			.unwrap_or(mount_point.as_str())
			.to_owned();
		if seen_keys.insert(dedup_key) {
			targets.push(EjectTarget {
				mount_point: mount_point.clone(),
				bsd_name: bsd_name.clone(),
				whole_disk: whole_disk.clone(),
			});
		}
	}
	targets
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn excludes_system_simulator_and_hidden_volume_mount_points() {
		assert!(is_excluded_mount_point("/"));
		assert!(is_excluded_mount_point("/System/Volumes/Data"));
		assert!(is_excluded_mount_point("/System/Volumes/Preboot"));
		assert!(is_excluded_mount_point("/private/var/vm"));
		assert!(is_excluded_mount_point(
			"/Library/Developer/CoreSimulator/Volumes/iOS_22A3351"
		));
		assert!(is_excluded_mount_point("/Volumes/.timemachine/backup"));
		assert!(is_excluded_mount_point("/dev"));

		assert!(!is_excluded_mount_point("/Volumes/SanDisk Extreme"));
		assert!(!is_excluded_mount_point("/Volumes/Firefox"));
		assert!(!is_excluded_mount_point("/Users/test/mnt/usb"));
	}

	#[test]
	fn classifies_and_filters_disk_types_accurately() {
		// Internal Apple SSD volume must be excluded.
		let internal_ssd = DiskProperties {
			volume_name: Some("Macintosh HD".into()),
			is_network: false,
			is_internal: Some(true),
			is_removable: false,
			is_ejectable: false,
			protocol: Some("Apple Fabric".into()),
			..DiskProperties::default()
		};
		assert!(!is_ejectable_disk(&internal_ssd));

		// Network share must be excluded.
		let smb_share = DiskProperties {
			volume_name: Some("NAS".into()),
			is_network: true,
			is_internal: Some(false),
			is_removable: false,
			is_ejectable: true,
			..DiskProperties::default()
		};
		assert!(!is_ejectable_disk(&smb_share));

		// External APFS SSD (often reports removable=false, ejectable=false, internal=false).
		let external_ssd = DiskProperties {
			volume_name: Some("Backup SSD".into()),
			is_network: false,
			is_internal: Some(false),
			is_removable: false,
			is_ejectable: false,
			protocol: Some("USB".into()),
			model: Some("Extreme SSD".into()),
			..DiskProperties::default()
		};
		assert!(is_ejectable_disk(&external_ssd));
		assert_eq!(classify_disk_kind(&external_ssd), DiskKind::ExternalDrive);

		// USB flash drive.
		let usb_stick = DiskProperties {
			volume_name: Some("MyUSB".into()),
			is_network: false,
			is_internal: Some(false),
			is_removable: true,
			is_ejectable: true,
			protocol: Some("USB".into()),
			..DiskProperties::default()
		};
		assert!(is_ejectable_disk(&usb_stick));
		assert_eq!(classify_disk_kind(&usb_stick), DiskKind::UsbDrive);

		// Built-in MacBook Pro SD card slot (may report internal=true alongside removable=true).
		let builtin_sd = DiskProperties {
			volume_name: Some("CAMERA".into()),
			is_network: false,
			is_internal: Some(true),
			is_removable: true,
			is_ejectable: true,
			protocol: Some("Secure Digital".into()),
			..DiskProperties::default()
		};
		assert!(is_ejectable_disk(&builtin_sd));
		assert_eq!(classify_disk_kind(&builtin_sd), DiskKind::SdCard);

		// Virtual disk image (.dmg), including APFS disk images with ejectable=false.
		let apfs_dmg = DiskProperties {
			volume_name: Some("Firefox".into()),
			is_network: false,
			is_internal: None,
			is_removable: false,
			is_ejectable: false,
			protocol: Some("Disk Image".into()),
			model: Some("Disk Image".into()),
			..DiskProperties::default()
		};
		assert!(is_ejectable_disk(&apfs_dmg));
		assert_eq!(classify_disk_kind(&apfs_dmg), DiskKind::DiskImage);
	}

	#[test]
	fn formats_disk_sizes_and_deduplicates_whole_disk_targets() {
		assert_eq!(format_byte_size(512), "512 B");
		assert_eq!(format_byte_size(1_500_000), "1.5 MB");
		assert_eq!(format_byte_size(256_000_000_000), "256 GB");
		assert_eq!(format_byte_size(2_000_000_000_000), "2.0 TB");

		let records = vec![
			IndexRecord {
				id: "disk:/Volumes/PartA".into(),
				kind: ItemKind::Disk,
				title: "PartA".into(),
				subtitle: None,
				aliases: Vec::new(),
				icon_key: "volume:/Volumes/PartA".into(),
				payload: ItemPayload::Disk {
					mount_point: "/Volumes/PartA".into(),
					bsd_name: Some("disk4s1".into()),
					whole_disk: Some("disk4".into()),
					kind_label: "External Drive".into(),
					size_bytes: None,
				},
			},
			IndexRecord {
				id: "disk:/Volumes/PartB".into(),
				kind: ItemKind::Disk,
				title: "PartB".into(),
				subtitle: None,
				aliases: Vec::new(),
				icon_key: "volume:/Volumes/PartB".into(),
				payload: ItemPayload::Disk {
					mount_point: "/Volumes/PartB".into(),
					bsd_name: Some("disk4s2".into()),
					whole_disk: Some("disk4".into()),
					kind_label: "External Drive".into(),
					size_bytes: None,
				},
			},
			IndexRecord {
				id: "disk:/Volumes/AppDMG".into(),
				kind: ItemKind::Disk,
				title: "AppDMG".into(),
				subtitle: None,
				aliases: Vec::new(),
				icon_key: "volume:/Volumes/AppDMG".into(),
				payload: ItemPayload::Disk {
					mount_point: "/Volumes/AppDMG".into(),
					bsd_name: Some("disk6s1".into()),
					whole_disk: Some("disk6".into()),
					kind_label: "Disk Image".into(),
					size_bytes: None,
				},
			},
		];

		let targets = deduplicate_eject_targets(&records);
		assert_eq!(targets.len(), 2);
		assert_eq!(targets[0].mount_point, "/Volumes/PartA");
		assert_eq!(targets[1].mount_point, "/Volumes/AppDMG");
	}

	#[test]
	fn refuses_protected_mount_points_in_eject_disk() {
		assert!(matches!(
			eject_disk("/", None),
			Err(DiskEjectError::Refused(_))
		));
		assert!(matches!(
			eject_disk("/System/Volumes/Data", None),
			Err(DiskEjectError::Refused(_))
		));
	}

	#[test]
	fn filters_disk_aliases_by_preferred_languages() {
		let props = DiskProperties::default();

		let en = build_disk_aliases(
			"MyUSB",
			DiskKind::UsbDrive,
			&props,
			"disk4s1",
			AliasLanguages::from_preferred_languages(&["en-US"]),
		);
		assert!(en.iter().any(|a| a == "USB Drive"));
		assert!(!en.iter().any(|a| a == "U盘"));
		assert!(!en.iter().any(|a| a == "隨身碟"));

		let hans = build_disk_aliases(
			"MyUSB",
			DiskKind::UsbDrive,
			&props,
			"disk4s1",
			AliasLanguages::from_preferred_languages(&["zh-Hans-US", "en-US"]),
		);
		assert!(hans.iter().any(|a| a == "U盘"));
		assert!(!hans.iter().any(|a| a == "隨身碟"));

		let hant = build_disk_aliases(
			"MyUSB",
			DiskKind::UsbDrive,
			&props,
			"disk4s1",
			AliasLanguages::from_preferred_languages(&["zh-Hant-TW", "en-US"]),
		);
		assert!(hant.iter().any(|a| a == "隨身碟"));
		assert!(!hant.iter().any(|a| a == "U盘"));
	}

	#[test]
	fn enumerates_ejectable_disks_without_panicking() {
		let disks = enumerate_ejectable_disks();
		for disk in disks {
			assert_eq!(disk.kind, ItemKind::Disk);
			assert!(!disk.title.is_empty());
			assert!(matches!(disk.payload, ItemPayload::Disk { .. }));
		}
	}
}
