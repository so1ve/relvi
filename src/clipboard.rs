mod history;
mod session;
mod watch;

use std::collections::HashSet;
use std::error::Error;
use std::sync::Arc;

use gtk::prelude::*;
use gtk::{gdk, glib};
use wl_clipboard_watch::Writer;

pub use self::history::History;
pub use self::session::{Change, Session};
use crate::image::Image;

pub const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_EXTRA_FORMAT_BYTES: usize = 1024 * 1024;
const MAX_EXTRA_FORMATS: usize = 16;
const MAX_TEXT_BYTES: usize = 64 * 1024;
const INTERNAL_MIME_TYPE: &str = "application/x-relvi-internal";
const TEXT_MIME_TYPES: [&str; 5] = [
    "text/plain;charset=utf-8",
    "text/plain",
    "UTF8_STRING",
    "STRING",
    "TEXT",
];

enum ClipboardWriter {
    Uninitialized,
    Connected(Writer),
    Unavailable,
}

impl ClipboardWriter {
    const fn new() -> Self {
        Self::Uninitialized
    }

    fn copy(&mut self, entry: &Entry, clipboard: &gdk::Clipboard) -> Result<(), Box<dyn Error>> {
        let selection = offers(entry)?;
        if matches!(self, Self::Uninitialized) {
            *self = match Writer::connect() {
                Ok(writer) => Self::Connected(writer),
                Err(_) => Self::Unavailable,
            };
        }

        match self {
            Self::Connected(writer) => {
                if let Err(error) = writer.set(selection) {
                    *self = Self::Uninitialized;

                    return Err(error.into());
                }
            }
            Self::Unavailable => {
                clipboard.set_content(Some(&content_provider(&selection)))?;
            }
            Self::Uninitialized => unreachable!(),
        }

        Ok(())
    }
}

#[derive(Clone)]
pub struct Format {
    pub mime_type: String,
    pub bytes: Arc<[u8]>,
}

pub struct FormatCollector {
    formats: Vec<Format>,
    seen: HashSet<String>,
    total_bytes: usize,
}

impl FormatCollector {
    pub fn new() -> Self {
        Self {
            formats: Vec::new(),
            seen: HashSet::new(),
            total_bytes: 0,
        }
    }

    pub const fn is_full(&self) -> bool {
        self.formats.len() >= MAX_EXTRA_FORMATS
    }

    pub const fn remaining_bytes(&self) -> usize {
        MAX_EXTRA_FORMAT_BYTES.saturating_sub(self.total_bytes)
    }

    pub fn accepts(&self, mime_type: &str) -> bool {
        !self.is_full() && is_valid_mime_type(mime_type) && !self.seen.contains(mime_type)
    }

    pub fn push(&mut self, mime_type: String, bytes: Vec<u8>) {
        if !self.accepts(&mime_type) || bytes.len() > self.remaining_bytes() {
            return;
        }

        self.total_bytes += bytes.len();
        self.seen.insert(mime_type.clone());
        self.formats.push(Format {
            mime_type,
            bytes: Arc::from(bytes),
        });
    }

    pub fn finish(self) -> Vec<Format> {
        self.formats
    }
}

pub enum Content {
    Text(Arc<str>),
    Image(Image),
}

pub struct Entry {
    pub id: String,
    pub content: Content,
    pub formats: Vec<Format>,
    pub preview: String,
    searchable: String,
}

impl Entry {
    pub fn from_text(text: Arc<str>, formats: Vec<Format>) -> Result<Self, Box<dyn Error>> {
        if text.len() > MAX_TEXT_BYTES || text.trim().is_empty() || text.contains('\0') {
            return Err("invalid clipboard text".into());
        }

        let preview = text.trim().chars().take(160).collect();
        let searchable = text.to_lowercase();
        let id = entry_id(text.as_bytes(), &formats);

        Ok(Self {
            id,
            content: Content::Text(text),
            formats,
            preview,
            searchable,
        })
    }

    pub fn from_image(bytes: Vec<u8>, formats: Vec<Format>) -> Result<Self, Box<dyn Error>> {
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err("clipboard image exceeds 16 MiB".into());
        }

        let image = Image::decode(bytes)?;
        let id = entry_id(&image.bytes, &formats);
        let preview = format!("Image · {} × {}", image.width, image.height);
        let searchable = format!("{preview} {}", image.mime_type).to_lowercase();

        Ok(Self {
            id,
            content: Content::Image(image),
            formats,
            preview,
            searchable,
        })
    }

    fn memory_size(&self) -> usize {
        let extra: usize = self
            .formats
            .iter()
            .map(|format| format.mime_type.len() + format.bytes.len())
            .sum();

        self.preview.len()
            + self.searchable.len()
            + extra
            + match &self.content {
                Content::Text(text) => text.len(),
                Content::Image(image) => image.memory_size(),
            }
    }
}

pub fn blob_id(bytes: &[u8]) -> String {
    glib::compute_checksum_for_data(glib::ChecksumType::Sha256, bytes)
        .unwrap()
        .to_string()
}

fn entry_id(primary: &[u8], formats: &[Format]) -> String {
    if formats.is_empty() {
        return blob_id(primary);
    }

    let mut checksum = glib::Checksum::new(glib::ChecksumType::Sha256).unwrap();
    checksum.update(primary);

    let mut ordered: Vec<_> = formats.iter().collect();
    ordered.sort_by(|left, right| left.mime_type.cmp(&right.mime_type));
    for format in ordered {
        checksum.update(b"\0");
        checksum.update(format.mime_type.as_bytes());
        checksum.update(b"\0");
        checksum.update(&(format.bytes.len() as u64).to_le_bytes());
        checksum.update(&format.bytes);
    }

    checksum.string().unwrap()
}

fn is_valid_mime_type(mime_type: &str) -> bool {
    !mime_type.is_empty()
        && !mime_type
            .bytes()
            .any(|byte| matches!(byte, 0 | b'\r' | b'\n'))
}

type Offer = (String, Arc<[u8]>);

fn offers(entry: &Entry) -> Result<Vec<Offer>, Box<dyn Error>> {
    let mut result = Vec::with_capacity(entry.formats.len() + TEXT_MIME_TYPES.len() + 2);

    match &entry.content {
        Content::Text(text) => {
            for format in &entry.formats {
                result.push((format.mime_type.clone(), Arc::clone(&format.bytes)));
            }
            let text_bytes: Arc<[u8]> = Arc::from(text.as_bytes());
            for mime_type in TEXT_MIME_TYPES {
                result.push((mime_type.to_owned(), Arc::clone(&text_bytes)));
            }
        }
        Content::Image(image) => {
            result.push((image.mime_type.clone(), Arc::from(image.bytes.as_ref())));
            if !image.mime_type.eq_ignore_ascii_case("image/png") {
                let png = image.full_texture()?.save_to_png_bytes();
                result.push(("image/png".to_owned(), Arc::from(png.as_ref())));
            }
            for format in &entry.formats {
                result.push((format.mime_type.clone(), Arc::clone(&format.bytes)));
            }
        }
    }

    result.push((INTERNAL_MIME_TYPE.to_owned(), Arc::from([])));

    Ok(result)
}

fn content_provider(selection: &[Offer]) -> gdk::ContentProvider {
    let providers: Vec<_> = selection
        .iter()
        .filter(|(mime_type, _)| mime_type.contains('/'))
        .map(|(mime_type, bytes)| {
            gdk::ContentProvider::for_bytes(mime_type, &glib::Bytes::from(bytes.as_ref()))
        })
        .collect();

    gdk::ContentProvider::new_union(&providers)
}

#[cfg(test)]
mod tests {
    use gtk::gdk_pixbuf::{Colorspace, Pixbuf};
    use gtk::gio;

    use super::*;

    fn read_provider_bytes(provider: &gdk::ContentProvider, mime_type: &str) -> glib::Bytes {
        let context = glib::MainContext::default();
        let output = gio::MemoryOutputStream::new_resizable();
        context
            .block_on(provider.write_mime_type_future(mime_type, &output, glib::Priority::DEFAULT))
            .unwrap();
        output.close(gio::Cancellable::NONE).unwrap();

        output.steal_as_bytes()
    }

    #[test]
    fn jpeg_offers_original_and_full_res_png() {
        let pixbuf = Pixbuf::new(Colorspace::Rgb, false, 8, 1200, 800).unwrap();
        pixbuf.fill(0x3366_99ff);
        let jpeg = pixbuf.save_to_bufferv("jpeg", &[]).unwrap();

        let entry = Entry::from_image(jpeg.clone(), Vec::new()).unwrap();
        let Content::Image(image) = &entry.content else {
            panic!("expected image entry");
        };
        assert_eq!(image.mime_type, "image/jpeg");
        assert_eq!((image.width, image.height), (1200, 800));
        assert_eq!((image.texture.width(), image.texture.height()), (1024, 682));

        let selection = offers(&entry).unwrap();
        let provider = content_provider(&selection);
        let formats = provider.formats();
        assert!(formats.contain_mime_type("image/jpeg"));
        assert!(formats.contain_mime_type("image/png"));
        assert!(formats.contain_mime_type(INTERNAL_MIME_TYPE));

        assert_eq!(
            read_provider_bytes(&provider, "image/jpeg").as_ref(),
            jpeg.as_slice()
        );

        let png_bytes = read_provider_bytes(&provider, "image/png");
        assert!(png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        let decoded_png = Image::decode(png_bytes.to_vec()).unwrap();
        assert_eq!((decoded_png.width, decoded_png.height), (1200, 800));
    }

    #[test]
    fn png_and_text_offers_include_internal_marker() {
        let pixbuf = Pixbuf::new(Colorspace::Rgb, false, 8, 16, 16).unwrap();
        pixbuf.fill(0xff00_00ff);
        let png = pixbuf.save_to_bufferv("png", &[]).unwrap();

        let image_entry = Entry::from_image(png, Vec::new()).unwrap();
        let image_selection = offers(&image_entry).unwrap();
        assert_eq!(
            image_selection
                .iter()
                .filter(|(mime, _)| mime == "image/png")
                .count(),
            1
        );
        let image_formats = content_provider(&image_selection).formats();
        assert!(image_formats.contain_mime_type("image/png"));
        assert!(image_formats.contain_mime_type(INTERNAL_MIME_TYPE));

        let text_entry = Entry::from_text("hello".into(), Vec::new()).unwrap();
        let text_formats = content_provider(&offers(&text_entry).unwrap()).formats();
        assert!(text_formats.contain_mime_type("text/plain;charset=utf-8"));
        assert!(text_formats.contain_mime_type(INTERNAL_MIME_TYPE));
    }

    #[test]
    fn custom_formats_are_offered_verbatim_and_distinguish_entries() {
        let plain = Entry::from_text("[微笑]".into(), Vec::new()).unwrap();
        let rich = Entry::from_text(
            "[微笑]".into(),
            vec![
                Format {
                    mime_type: "QQ_Unicode_RichEdit_Format".into(),
                    bytes: Arc::from(b"<QQRichEditFormat/>".as_slice()),
                },
                Format {
                    mime_type: "text/html".into(),
                    bytes: Arc::from("<span>[微笑]</span>".as_bytes()),
                },
            ],
        )
        .unwrap();

        assert_ne!(plain.id, rich.id);

        let offered = offers(&rich).unwrap();
        assert!(
            offered
                .iter()
                .any(|(mime, bytes)| mime == "QQ_Unicode_RichEdit_Format"
                    && bytes.as_ref() == b"<QQRichEditFormat/>")
        );
        assert!(offered.iter().any(|(mime, bytes)| mime == "text/html"
            && bytes.as_ref() == "<span>[微笑]</span>".as_bytes()));
        assert!(
            offered
                .iter()
                .any(|(mime, bytes)| mime == "text/plain;charset=utf-8"
                    && bytes.as_ref() == "[微笑]".as_bytes())
        );
        assert!(offered.iter().any(|(mime, _)| mime == INTERNAL_MIME_TYPE));
    }
}
