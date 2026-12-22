use std::collections::HashSet;
use std::error::Error;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tracing::warn;

use super::{Writer, load_json, save_json, write_file};
use crate::clipboard::{Content, Entry, Format, FormatCollector, MAX_IMAGE_BYTES, blob_id};

#[derive(Deserialize, Serialize)]
struct StoredFormat {
    mime: String,
    file: String,
}

#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum StoredEntry {
    Text(Arc<str>),
    RichText {
        text: Arc<str>,
        formats: Vec<StoredFormat>,
    },
    Image {
        image: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        formats: Vec<StoredFormat>,
    },
}

fn is_blob_name(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn read_blob(directory: &Path, name: &str, max_bytes: usize) -> Result<Vec<u8>, Box<dyn Error>> {
    if !is_blob_name(name) {
        return Err("invalid clipboard blob filename".into());
    }

    let mut bytes = Vec::new();
    File::open(directory.join(name))?
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > max_bytes {
        return Err("clipboard blob exceeds size limit".into());
    }

    Ok(bytes)
}

fn read_formats(directory: &Path, stored: Vec<StoredFormat>) -> Vec<Format> {
    let mut formats = FormatCollector::new();
    for format in stored {
        if formats.is_full() {
            break;
        }
        if !formats.accepts(&format.mime) {
            continue;
        }
        match read_blob(directory, &format.file, formats.remaining_bytes()) {
            Ok(bytes) => formats.push(format.mime, bytes),
            Err(error) => {
                warn!(%error, mime_type = format.mime, "Could not load clipboard format");
            }
        }
    }

    formats.finish()
}

fn read_image(
    directory: &Path,
    name: &str,
    formats: Vec<StoredFormat>,
) -> Result<Entry, Box<dyn Error>> {
    let bytes = read_blob(directory, name, MAX_IMAGE_BYTES)?;
    let formats = read_formats(directory, formats);

    Entry::from_image(bytes, formats)
}

fn store_blob(
    directory: &Path,
    bytes: &[u8],
    blobs: &mut HashSet<String>,
) -> Result<String, Box<dyn Error>> {
    let id = blob_id(bytes);
    let target = directory.join(&id);
    if !target.try_exists()? {
        write_file(&target, bytes)?;
    }
    blobs.insert(id.clone());

    Ok(id)
}

fn store_formats(
    directory: &Path,
    formats: &[Format],
    blobs: &mut HashSet<String>,
) -> Result<Vec<StoredFormat>, Box<dyn Error>> {
    let mut stored = Vec::with_capacity(formats.len());
    for format in formats {
        let file = store_blob(directory, &format.bytes, blobs)?;
        stored.push(StoredFormat {
            mime: format.mime_type.clone(),
            file,
        });
    }

    Ok(stored)
}

fn save_entries(path: &Path, entries: &[Arc<Entry>]) -> Result<(), Box<dyn Error>> {
    let directory = path.with_extension("");
    let mut saved = Vec::with_capacity(entries.len());
    let mut blobs = HashSet::new();

    for entry in entries {
        let formats = store_formats(&directory, &entry.formats, &mut blobs)?;
        saved.push(match &entry.content {
            Content::Text(text) if formats.is_empty() => StoredEntry::Text(Arc::clone(text)),
            Content::Text(text) => StoredEntry::RichText {
                text: Arc::clone(text),
                formats,
            },
            Content::Image(image) => StoredEntry::Image {
                image: store_blob(&directory, &image.bytes, &mut blobs)?,
                formats,
            },
        });
    }

    // Commit references only after their files exist; delete unused files
    // last.
    save_json(path, &saved)?;
    let files = match fs::read_dir(&directory) {
        Ok(files) => files,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    for file in files {
        let file = file?;
        let name = file.file_name();
        let name = name.to_string_lossy();
        if is_blob_name(&name) && !blobs.contains(name.as_ref()) && file.file_type()?.is_file() {
            fs::remove_file(file.path())?;
        }
    }

    Ok(())
}

pub struct ClipboardStore {
    path: PathBuf,
    writer: Writer<Vec<Arc<Entry>>>,
}

impl ClipboardStore {
    pub fn new(path: PathBuf) -> Self {
        Self {
            writer: Writer::new(path.clone(), |path, entries| save_entries(path, entries)),
            path,
        }
    }

    pub fn load(&self) -> io::Result<impl Iterator<Item = Arc<Entry>>> {
        let saved = load_json::<Vec<StoredEntry>>(&self.path)?.unwrap_or_default();
        let directory = self.path.with_extension("");

        Ok(saved.into_iter().filter_map(move |entry| {
            let entry = match entry {
                StoredEntry::Text(text) => Entry::from_text(text, Vec::new()),
                StoredEntry::RichText { text, formats } => {
                    Entry::from_text(text, read_formats(&directory, formats))
                }
                StoredEntry::Image { image, formats } => read_image(&directory, &image, formats),
            };

            match entry {
                Ok(entry) => Some(Arc::new(entry)),
                Err(error) => {
                    warn!(%error, "Could not load clipboard entry");

                    None
                }
            }
        }))
    }

    pub fn save(&mut self, entries: Vec<Arc<Entry>>) {
        self.writer.save(entries);
    }
}

#[cfg(test)]
mod tests {
    use std::time::{SystemTime, UNIX_EPOCH};

    use gtk::glib;

    use super::*;

    fn temp_store_path(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("relvi-{name}-{nanos}/clipboard.json"))
    }

    #[test]
    fn roundtrips_rich_text_formats_and_cleans_up_removed_blobs() {
        let path = temp_store_path("rich-clipboard");
        let dir = path.with_extension("");
        let qq_payload = b"\xff\xfe<QQRichEditFormat><Info/></QQRichEditFormat>";
        let html_payload = b"<span>[smile]</span>";

        let rich = Arc::new(
            Entry::from_text(
                "[smile]".into(),
                vec![
                    Format {
                        mime_type: "QQ_Unicode_RichEdit_Format".into(),
                        bytes: glib::Bytes::from_static(qq_payload),
                    },
                    Format {
                        mime_type: "text/html".into(),
                        bytes: glib::Bytes::from_static(html_payload),
                    },
                ],
            )
            .unwrap(),
        );
        let plain = Arc::new(Entry::from_text("plain".into(), Vec::new()).unwrap());

        save_entries(&path, &[Arc::clone(&rich), Arc::clone(&plain)]).unwrap();

        let store = ClipboardStore::new(path.clone());
        let loaded: Vec<_> = store.load().unwrap().collect();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].id, rich.id);
        assert_eq!(loaded[0].formats.len(), 2);
        assert_eq!(loaded[0].formats[0].mime_type, "QQ_Unicode_RichEdit_Format");
        assert_eq!(loaded[0].formats[0].bytes.as_ref(), qq_payload);
        assert_eq!(loaded[0].formats[1].mime_type, "text/html");
        assert_eq!(loaded[0].formats[1].bytes.as_ref(), html_payload);
        assert!(loaded[1].formats.is_empty());

        save_entries(&path, &[plain]).unwrap();
        let remaining: Vec<_> = fs::read_dir(&dir).unwrap().collect();
        assert!(remaining.is_empty());

        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
}
