use std::sync::Arc;
use std::thread;
use std::time::Duration;

use gtk::gdk_pixbuf::Pixbuf;
use tracing::{debug, error, warn};
use wl_clipboard_watch::{Config, Event, Transfer, Watcher};

use super::{Entry, FormatCollector, MAX_IMAGE_BYTES};

fn is_x11_meta_target(mime_type: &str) -> bool {
    matches!(
        mime_type,
        "TARGETS"
            | "MULTIPLE"
            | "TIMESTAMP"
            | "SAVE_TARGETS"
            | "DELETE"
            | "INSERT_SELECTION"
            | "INSERT_PROPERTY"
            | "ATOM"
            | "ATOM_PAIR"
            | "COMPOUND_TEXT"
    )
}

fn is_plain_text_mime(mime_type: &str) -> bool {
    let base = mime_type.split(';').next().unwrap_or(mime_type).trim();

    base.eq_ignore_ascii_case("text/plain")
        || matches!(mime_type, "UTF8_STRING" | "STRING" | "TEXT")
}

fn should_capture_extra(mime_type: &str, primary_is_image: bool) -> bool {
    if is_x11_meta_target(mime_type)
        || mime_type.eq_ignore_ascii_case(super::INTERNAL_MIME_TYPE)
        || mime_type.eq_ignore_ascii_case("x-kde-passwordManagerHint")
    {
        return false;
    }

    if primary_is_image {
        let base = mime_type.split(';').next().unwrap_or(mime_type).trim();

        !base
            .get(..6)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("image/"))
    } else {
        !is_plain_text_mime(mime_type)
    }
}

pub fn watch() -> async_channel::Receiver<Result<Arc<Entry>, String>> {
    let (updates, events) = async_channel::bounded(8);

    thread::spawn(move || {
        let mut image_types: Vec<_> = Pixbuf::formats()
            .into_iter()
            .filter(|format| !format.is_disabled())
            .flat_map(|format| format.mime_types())
            .collect();
        image_types.sort_by_key(|mime| mime.as_str() != "image/png");

        let config = Config::new(MAX_IMAGE_BYTES, Duration::from_secs(5)).unwrap();
        let mut watcher = match Watcher::connect_with(config) {
            Ok(watcher) => watcher,
            Err(error) => {
                error!(%error, "Could not connect to clipboard");
                let _ = updates.send_blocking(Err(error.to_string()));

                return;
            }
        };

        debug!("Clipboard monitoring started");

        'selections: while !updates.is_closed() {
            let selection = match watcher.next_event() {
                Ok(Event::Selection(selection)) => selection,
                Ok(Event::Cleared) => continue,
                Err(error) => {
                    error!(%error, "Clipboard monitoring failed");
                    let _ = updates.send_blocking(Err(error.to_string()));

                    break;
                }
            };

            if selection.offers("x-kde-passwordManagerHint")
                || selection.offers(super::INTERNAL_MIME_TYPE)
            {
                continue;
            }

            let offered = |preferred: &str| {
                selection
                    .mime_types()
                    .iter()
                    .find(|mime| mime.eq_ignore_ascii_case(preferred))
            };
            let image_type = image_types.iter().find_map(|mime| offered(mime));
            let primary_is_image = image_type.is_some();
            let mime_type = image_type.or_else(|| {
                ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"]
                    .into_iter()
                    .find_map(offered)
            });
            let Some(mime_type) = mime_type else {
                continue;
            };

            let bytes = match watcher.receive(&selection, mime_type) {
                Ok(Transfer::Complete(bytes)) => bytes,
                Ok(Transfer::Stale) => continue,
                Err(error) => {
                    warn!(%error, mime_type, "Could not read clipboard content");

                    continue;
                }
            };

            let mut formats = FormatCollector::new();
            for extra_mime in selection.mime_types() {
                if formats.is_full() {
                    break;
                }
                if extra_mime == mime_type
                    || !should_capture_extra(extra_mime, primary_is_image)
                    || !formats.accepts(extra_mime)
                {
                    continue;
                }

                match watcher.receive(&selection, extra_mime) {
                    Ok(Transfer::Complete(data)) => formats.push(extra_mime.clone(), data),
                    Ok(Transfer::Stale) => continue 'selections,
                    Err(error) => {
                        warn!(%error, mime_type = extra_mime, "Could not read extra clipboard format");
                    }
                }
            }

            let formats = formats.finish();
            let decoded = if primary_is_image {
                Entry::from_image(bytes, formats)
            } else {
                String::from_utf8(bytes)
                    .map_err(Into::into)
                    .and_then(|text| Entry::from_text(text.into(), formats))
            };

            let entry = match decoded {
                Ok(entry) => entry,
                Err(error) => {
                    warn!(%error, mime_type, "Could not record clipboard content");

                    continue;
                }
            };

            if updates.send_blocking(Ok(Arc::new(entry))).is_err() {
                break;
            }
        }
    });

    events
}
