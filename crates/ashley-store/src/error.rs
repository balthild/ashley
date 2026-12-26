use std::path::PathBuf;
use std::{fmt, io};

/// Errors returned by [`crate`] persistence operations.
#[derive(Debug)]
pub enum StoreError {
	/// Could not locate the OS-standard application data directory.
	NoDataDir,
	/// Filesystem I/O failed.
	Io {
		/// File or directory involved in the failed operation, when known.
		path: Option<PathBuf>,
		/// Underlying OS I/O error.
		source: io::Error,
	},
	/// Serialization, deserialization, or store-metadata format error.
	Format(String),
}

impl StoreError {
	pub(crate) fn io(path: impl Into<Option<PathBuf>>, source: io::Error) -> Self {
		Self::Io {
			path: path.into(),
			source,
		}
	}

	pub(crate) fn format(message: impl Into<String>) -> Self {
		Self::Format(message.into())
	}
}

impl fmt::Display for StoreError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::NoDataDir => f.write_str("could not determine application data directory"),
			Self::Io {
				path: Some(path),
				source,
			} => write!(f, "storage I/O error at {}: {source}", path.display()),
			Self::Io { path: None, source } => write!(f, "storage I/O error: {source}"),
			Self::Format(msg) => write!(f, "storage format error: {msg}"),
		}
	}
}

impl std::error::Error for StoreError {
	fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
		match self {
			Self::Io { source, .. } => Some(source),
			Self::NoDataDir | Self::Format(_) => None,
		}
	}
}
