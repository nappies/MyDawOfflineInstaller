use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use zip::ZipArchive;

/// 8-byte magic signature placed at the very end of a stamped executable:
/// `[...original stub...][...payload zip...][zip_offset: u64 LE][zip_len: u64 LE][b"MYDAWZIP"]`
pub const TRAILER_MAGIC: &[u8; 8] = b"MYDAWZIP";
pub const TRAILER_FOOTER_LEN: u64 = 24;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OfflineMeta {
    pub version: String,
    pub platform: String,
    pub plugin_file: String,
    pub config_zip: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PayloadSource {
    EmbeddedTrailer {
        exe_path: PathBuf,
        offset: u64,
        len: u64,
    },
    EmbeddedRawSfx {
        exe_path: PathBuf,
    },
    BundleResource {
        zip_path: PathBuf,
    },
    SidecarFile {
        zip_path: PathBuf,
    },
    UserSelected {
        zip_path: PathBuf,
    },
}

impl PayloadSource {
    pub fn kind_label(&self) -> &'static str {
        match self {
            PayloadSource::EmbeddedTrailer { .. } => "embedded-trailer",
            PayloadSource::EmbeddedRawSfx { .. } => "embedded-sfx",
            PayloadSource::BundleResource { .. } => "bundle-resource",
            PayloadSource::SidecarFile { .. } => "sidecar-zip",
            PayloadSource::UserSelected { .. } => "user-selected",
        }
    }

    pub fn display_path(&self) -> String {
        match self {
            PayloadSource::EmbeddedTrailer { exe_path, .. }
            | PayloadSource::EmbeddedRawSfx { exe_path } => exe_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| exe_path.display().to_string()),
            PayloadSource::BundleResource { zip_path }
            | PayloadSource::SidecarFile { zip_path }
            | PayloadSource::UserSelected { zip_path } => zip_path.display().to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PayloadSummary {
    pub found: bool,
    pub source_kind: String,
    pub source_label: String,
    pub meta: Option<OfflineMeta>,
    pub plugin_entry: Option<String>,
    pub config_entry: Option<String>,
    pub plugin_size: u64,
    pub config_size: u64,
    pub platform_mismatch: bool,
    pub current_platform: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ResolvedPayload {
    pub source: PayloadSource,
    pub meta: OfflineMeta,
    pub plugin_entry: String,
    pub config_entry: String,
    pub plugin_size: u64,
    pub config_size: u64,
}

impl ResolvedPayload {
    pub fn to_summary(&self) -> PayloadSummary {
        let current = current_platform_id().to_string();
        let mismatch = !self.meta.platform.is_empty()
            && self.meta.platform != "unknown"
            && current != "unknown"
            && self.meta.platform != current;
        PayloadSummary {
            found: true,
            source_kind: self.source.kind_label().to_string(),
            source_label: self.source.display_path(),
            meta: Some(self.meta.clone()),
            plugin_entry: Some(self.plugin_entry.clone()),
            config_entry: Some(self.config_entry.clone()),
            plugin_size: self.plugin_size,
            config_size: self.config_size,
            platform_mismatch: mismatch,
            current_platform: current,
            error: None,
        }
    }
}

pub fn missing_payload_summary(err: String) -> PayloadSummary {
    PayloadSummary {
        found: false,
        source_kind: "none".to_string(),
        source_label: String::new(),
        meta: None,
        plugin_entry: None,
        config_entry: None,
        plugin_size: 0,
        config_size: 0,
        platform_mismatch: false,
        current_platform: current_platform_id().to_string(),
        error: Some(err),
    }
}

pub fn current_platform_id() -> &'static str {
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "win64"
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "macos_arm64"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "macos_x64"
    }
    #[cfg(not(any(
        all(target_os = "windows", target_arch = "x86_64"),
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64")
    )))]
    {
        "unknown"
    }
}

/// A `Read + Seek` view clamped to `[offset, offset + len)` inside an underlying stream.
pub struct BoundedReader<R> {
    inner: R,
    offset: u64,
    len: u64,
    pos: u64,
}

impl<R: Read + Seek> BoundedReader<R> {
    pub fn new(mut inner: R, offset: u64, len: u64) -> io::Result<Self> {
        inner.seek(SeekFrom::Start(offset))?;
        Ok(Self {
            inner,
            offset,
            len,
            pos: 0,
        })
    }
}

impl<R: Read> Read for BoundedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.len {
            return Ok(0);
        }
        let remaining = (self.len - self.pos) as usize;
        let to_read = buf.len().min(remaining);
        let n = self.inner.read(&mut buf[..to_read])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl<R: Seek> Seek for BoundedReader<R> {
    fn seek(&mut self, style: SeekFrom) -> io::Result<u64> {
        let new_pos: i64 = match style {
            SeekFrom::Start(p) => p as i64,
            SeekFrom::End(d) => (self.len as i64) + d,
            SeekFrom::Current(d) => (self.pos as i64) + d,
        };
        if new_pos < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid seek to a negative position",
            ));
        }
        let clamped = (new_pos as u64).min(self.len);
        self.inner.seek(SeekFrom::Start(self.offset + clamped))?;
        self.pos = clamped;
        Ok(self.pos)
    }
}

pub enum PayloadReader {
    Bounded(BoundedReader<File>),
    Plain(File),
}

impl Read for PayloadReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            PayloadReader::Bounded(r) => r.read(buf),
            PayloadReader::Plain(f) => f.read(buf),
        }
    }
}

impl Seek for PayloadReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        match self {
            PayloadReader::Bounded(r) => r.seek(pos),
            PayloadReader::Plain(f) => f.seek(pos),
        }
    }
}

/// Checks if `path` ends with the 24-byte `MYDAWZIP` trailer footer and returns `(offset, len)`.
pub fn read_trailer_bounds(path: &Path) -> io::Result<Option<(u64, u64)>> {
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    if file_len < TRAILER_FOOTER_LEN {
        return Ok(None);
    }

    file.seek(SeekFrom::End(-(TRAILER_FOOTER_LEN as i64)))?;
    let mut footer = [0u8; 24];
    file.read_exact(&mut footer)?;

    if &footer[16..24] != TRAILER_MAGIC {
        return Ok(None);
    }

    let offset = u64::from_le_bytes(footer[0..8].try_into().unwrap());
    let len = u64::from_le_bytes(footer[8..16].try_into().unwrap());
    let data_end = file_len - TRAILER_FOOTER_LEN;

    if len == 0 || offset.checked_add(len).map_or(true, |end| end != data_end) {
        return Ok(None);
    }

    Ok(Some((offset, len)))
}

pub fn open_payload_archive(source: &PayloadSource) -> Result<ZipArchive<PayloadReader>, String> {
    let reader = match source {
        PayloadSource::EmbeddedTrailer {
            exe_path,
            offset,
            len,
        } => {
            let file = File::open(exe_path)
                .map_err(|e| format!("Failed to open executable {}: {e}", exe_path.display()))?;
            let bounded = BoundedReader::new(file, *offset, *len)
                .map_err(|e| format!("Failed to seek to embedded payload: {e}"))?;
            PayloadReader::Bounded(bounded)
        }
        PayloadSource::EmbeddedRawSfx { exe_path } => {
            let file = File::open(exe_path)
                .map_err(|e| format!("Failed to open executable {}: {e}", exe_path.display()))?;
            PayloadReader::Plain(file)
        }
        PayloadSource::BundleResource { zip_path }
        | PayloadSource::SidecarFile { zip_path }
        | PayloadSource::UserSelected { zip_path } => {
            let file = File::open(zip_path)
                .map_err(|e| format!("Failed to open payload {}: {e}", zip_path.display()))?;
            PayloadReader::Plain(file)
        }
    };

    ZipArchive::new(reader).map_err(|e| format!("Invalid ZIP archive: {e}"))
}

fn inspect_source(source: PayloadSource) -> Result<ResolvedPayload, String> {
    let mut archive = open_payload_archive(&source)?;

    let mut meta_opt: Option<OfflineMeta> = None;
    let mut plugin_entry: Option<(String, u64)> = None;
    let mut config_entry: Option<(String, u64)> = None;

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("Failed reading ZIP entry #{i}: {e}"))?;
        let raw_name = entry.name().replace('\\', "/");
        let lower = raw_name.to_lowercase();

        if lower == "offline_meta.json" {
            let mut buf = String::new();
            entry
                .read_to_string(&mut buf)
                .map_err(|e| format!("Failed reading offline_meta.json: {e}"))?;
            let parsed: OfflineMeta = serde_json::from_str(&buf)
                .map_err(|e| format!("Malformed offline_meta.json: {e}"))?;
            meta_opt = Some(parsed);
        } else if lower.starts_with("userplugins/reaper_mydaw_")
            && (lower.ends_with(".dll") || lower.ends_with(".dylib") || lower.ends_with(".so"))
        {
            plugin_entry = Some((raw_name, entry.size()));
        } else if lower.starts_with("data/mydaw/mydaw_config_") && lower.ends_with(".zip") {
            config_entry = Some((raw_name, entry.size()));
        }
    }

    // If offline_meta.json specified exact filenames, locate them explicitly if needed.
    if let Some(ref meta) = meta_opt {
        if plugin_entry.is_none() && !meta.plugin_file.is_empty() {
            let target = format!("userplugins/{}", meta.plugin_file.to_lowercase());
            for i in 0..archive.len() {
                if let Ok(entry) = archive.by_index(i) {
                    let norm = entry.name().replace('\\', "/");
                    if norm.to_lowercase() == target {
                        plugin_entry = Some((norm, entry.size()));
                        break;
                    }
                }
            }
        }
        if config_entry.is_none() && !meta.config_zip.is_empty() {
            let target = format!("data/mydaw/{}", meta.config_zip.to_lowercase());
            for i in 0..archive.len() {
                if let Ok(entry) = archive.by_index(i) {
                    let norm = entry.name().replace('\\', "/");
                    if norm.to_lowercase() == target {
                        config_entry = Some((norm, entry.size()));
                        break;
                    }
                }
            }
        }
    }

    let (plugin_path, plugin_size) = plugin_entry.ok_or_else(|| {
        "Payload archive is missing UserPlugins/reaper_MyDaw_* binary".to_string()
    })?;
    let (config_path, config_size) = config_entry.ok_or_else(|| {
        "Payload archive is missing Data/MyDaw/mydaw_config_*.zip archive".to_string()
    })?;

    let plugin_file = plugin_path
        .rsplit('/')
        .next()
        .unwrap_or(&plugin_path)
        .to_string();
    let config_zip = config_path
        .rsplit('/')
        .next()
        .unwrap_or(&config_path)
        .to_string();

    let meta = match meta_opt {
        Some(mut m) => {
            if m.plugin_file.is_empty() {
                m.plugin_file = plugin_file.clone();
            }
            if m.config_zip.is_empty() {
                m.config_zip = config_zip.clone();
            }
            if m.platform.is_empty() {
                m.platform = infer_platform(&plugin_file, &config_zip);
            }
            if m.version.is_empty() {
                m.version = "Offline".to_string();
            }
            m
        }
        None => OfflineMeta {
            version: "Offline".to_string(),
            platform: infer_platform(&plugin_file, &config_zip),
            plugin_file,
            config_zip,
        },
    };

    Ok(ResolvedPayload {
        source,
        meta,
        plugin_entry: plugin_path,
        config_entry: config_path,
        plugin_size,
        config_size,
    })
}

fn infer_platform(plugin_file: &str, config_zip: &str) -> String {
    let combined = format!("{plugin_file} {config_zip}").to_lowercase();
    if combined.contains("win64") || combined.ends_with(".dll") || plugin_file.to_lowercase().ends_with(".dll") {
        "win64".to_string()
    } else if combined.contains("arm64") {
        "macos_arm64".to_string()
    } else if combined.contains("macos_x64") || combined.contains("x64.dylib") {
        "macos_x64".to_string()
    } else {
        "unknown".to_string()
    }
}

fn find_zip_in_dir(dir: &Path) -> Vec<PathBuf> {
    let mut results = Vec::new();
    let exact_payload = dir.join("payload.zip");
    if exact_payload.is_file() {
        results.push(exact_payload);
    }

    let platform = current_platform_id();
    if platform != "unknown" {
        let plat_zip = dir.join(format!("MyDaw_Offline_{platform}.zip"));
        if plat_zip.is_file() {
            results.push(plat_zip);
        }
    }

    if let Ok(entries) = std::fs::read_dir(dir) {
        let mut others: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                if !p.is_file() {
                    return false;
                }
                let name = p
                    .file_name()
                    .map(|n| n.to_string_lossy().to_lowercase())
                    .unwrap_or_default();
                name.starts_with("mydaw_offline_") && name.ends_with(".zip")
            })
            .collect();
        others.sort();
        for p in others {
            if !results.contains(&p) {
                results.push(p);
            }
        }
    }

    results
}

/// Discovers the offline payload in priority order:
/// 1. Explicit override ZIP selected by the user
/// 2. Appended ZIP trailer with `MYDAWZIP` footer in `exe_path`
/// 3. Raw appended SFX ZIP at end of `exe_path`
/// 4. macOS `.app/Contents/Resources/` (`payload.zip` / `MyDaw_Offline_*.zip`)
/// 5. Sidecar ZIP next to `exe_path` (`payload.zip` / `MyDaw_Offline_*.zip`)
/// 6. Sidecar ZIP in current working directory (dev fallback)
pub fn discover_payload(
    exe_path: &Path,
    override_zip: Option<&Path>,
) -> Result<ResolvedPayload, String> {
    if let Some(path) = override_zip {
        return inspect_source(PayloadSource::UserSelected {
            zip_path: path.to_path_buf(),
        });
    }

    // 1. Explicit MYDAWZIP trailer
    if let Ok(Some((offset, len))) = read_trailer_bounds(exe_path) {
        if let Ok(resolved) = inspect_source(PayloadSource::EmbeddedTrailer {
            exe_path: exe_path.to_path_buf(),
            offset,
            len,
        }) {
            return Ok(resolved);
        }
    }

    // 2. Raw appended SFX ZIP (standard EOCD at end of binary)
    if exe_path.is_file() {
        if let Ok(resolved) = inspect_source(PayloadSource::EmbeddedRawSfx {
            exe_path: exe_path.to_path_buf(),
        }) {
            return Ok(resolved);
        }
    }

    // 3. macOS .app/Contents/Resources/
    if let Some(exe_dir) = exe_path.parent() {
        if let Some(contents_dir) = exe_dir.parent() {
            let resources_dir = contents_dir.join("Resources");
            if resources_dir.is_dir() {
                for cand in find_zip_in_dir(&resources_dir) {
                    if let Ok(resolved) =
                        inspect_source(PayloadSource::BundleResource { zip_path: cand })
                    {
                        return Ok(resolved);
                    }
                }
            }
        }

        // 4. Sidecar next to executable
        for cand in find_zip_in_dir(exe_dir) {
            if let Ok(resolved) = inspect_source(PayloadSource::SidecarFile { zip_path: cand }) {
                return Ok(resolved);
            }
        }
    }

    // 5. Dev fallback: current working directory
    if let Ok(cwd) = std::env::current_dir() {
        for cand in find_zip_in_dir(&cwd) {
            if let Ok(resolved) = inspect_source(PayloadSource::SidecarFile { zip_path: cand }) {
                return Ok(resolved);
            }
        }
    }

    Err(
        "No embedded offline payload or sidecar payload.zip / MyDaw_Offline_*.zip found."
            .to_string(),
    )
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::tempdir;
    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    pub fn build_test_payload_zip(include_meta: bool) -> Vec<u8> {
        let mut buf = io::Cursor::new(Vec::new());
        {
            let mut zw = ZipWriter::new(&mut buf);
            let opts = SimpleFileOptions::default();

            if include_meta {
                zw.start_file("offline_meta.json", opts).unwrap();
                let meta = serde_json::json!({
                    "version": "3.0.0",
                    "platform": "win64",
                    "plugin_file": "reaper_MyDaw_x64.dll",
                    "config_zip": "mydaw_config_win64.zip"
                });
                zw.write_all(meta.to_string().as_bytes()).unwrap();
            }

            zw.start_file("UserPlugins/reaper_MyDaw_x64.dll", opts)
                .unwrap();
            zw.write_all(b"FAKE_DLL_BINARY_CONTENT_12345").unwrap();

            zw.start_file("Data/MyDaw/mydaw_config_win64.zip", opts)
                .unwrap();
            zw.write_all(b"PK_FAKE_CONFIG_ZIP_CONTENT_67890").unwrap();

            zw.finish().unwrap();
        }
        buf.into_inner()
    }

    pub fn write_stamped_stub(dest: &Path, zip_bytes: &[u8]) {
        let stub = b"MZ_FAKE_EXECUTABLE_STUB_HEADER_BYTES_0123456789";
        let offset = stub.len() as u64;
        let len = zip_bytes.len() as u64;

        let mut f = File::create(dest).unwrap();
        f.write_all(stub).unwrap();
        f.write_all(zip_bytes).unwrap();
        f.write_all(&offset.to_le_bytes()).unwrap();
        f.write_all(&len.to_le_bytes()).unwrap();
        f.write_all(TRAILER_MAGIC).unwrap();
    }

    #[test]
    fn reads_stamped_trailer_payload() {
        let dir = tempdir().unwrap();
        let exe = dir.path().join("MyDaw_Offline_Setup_win64.exe");
        let zip_bytes = build_test_payload_zip(true);
        write_stamped_stub(&exe, &zip_bytes);

        let resolved = discover_payload(&exe, None).expect("should discover trailer payload");
        assert!(matches!(
            resolved.source,
            PayloadSource::EmbeddedTrailer { .. }
        ));
        assert_eq!(resolved.meta.version, "3.0.0");
        assert_eq!(resolved.meta.platform, "win64");
        assert_eq!(resolved.meta.plugin_file, "reaper_MyDaw_x64.dll");
        assert_eq!(resolved.meta.config_zip, "mydaw_config_win64.zip");
        assert_eq!(resolved.plugin_size, 29);
        assert_eq!(resolved.config_size, 32);
    }

    #[test]
    fn reads_raw_sfx_appended_zip_without_footer() {
        let dir = tempdir().unwrap();
        let exe = dir.path().join("raw_sfx_stub.exe");
        let zip_bytes = build_test_payload_zip(true);
        let mut f = File::create(&exe).unwrap();
        f.write_all(b"MZ_RAW_STUB_PREFIX").unwrap();
        f.write_all(&zip_bytes).unwrap();

        let resolved = discover_payload(&exe, None).expect("should read raw SFX ZIP");
        assert!(matches!(
            resolved.source,
            PayloadSource::EmbeddedRawSfx { .. }
        ));
        assert_eq!(resolved.meta.version, "3.0.0");
    }

    #[test]
    fn reads_sidecar_zip_and_infers_missing_meta() {
        let dir = tempdir().unwrap();
        let exe = dir.path().join("mydaw-offline-stub.exe");
        std::fs::write(&exe, b"MZ_PLAIN_STUB").unwrap();
        let sidecar = dir.path().join("MyDaw_Offline_win64.zip");
        std::fs::write(&sidecar, build_test_payload_zip(false)).unwrap();

        let resolved = discover_payload(&exe, None).expect("should discover sidecar zip");
        assert!(matches!(resolved.source, PayloadSource::SidecarFile { .. }));
        assert_eq!(resolved.meta.platform, "win64");
        assert_eq!(resolved.meta.plugin_file, "reaper_MyDaw_x64.dll");
        assert_eq!(resolved.meta.config_zip, "mydaw_config_win64.zip");
    }
}
