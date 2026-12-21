//! This computer's clipboard as the host's rich clipboard sees it (DESK-3): formatted text with
//! its plain text, a picture as PNG, or plain text. Only touched when the panel's buttons ask.

use gtk4::{gdk, glib, prelude::*};
use streetlight_client_core::ClipboardContent;
use streetlight_proto::control::{MAX_CLIPBOARD_HTML, MAX_CLIPBOARD_PNG, clipboard_html};

const HTML: &str = "text/html";
const PNG: &str = "image/png";

/// What the panel calls it.
pub(crate) fn kind(content: &ClipboardContent) -> &'static str {
    match content {
        ClipboardContent::Text(_) => "text",
        ClipboardContent::Png(_) => "picture",
        ClipboardContent::Html { .. } => "formatted text",
    }
}

/// The richest thing on this computer's clipboard. Formatted text comes with its plain text,
/// and a picture in any format as PNG. Formatted text too large to send comes as plain text.
pub(crate) async fn local(clipboard: &gdk::Clipboard) -> Result<ClipboardContent, String> {
    let formats = clipboard.formats();
    let picture = formats.contains_type(gdk::Texture::static_type())
        || formats.mime_types().iter().any(|mime| mime.starts_with("image/"));
    let plain = formats.contains_type(String::static_type())
        || formats.mime_types().iter().any(|mime| mime.starts_with("text/plain"));
    let text = || async {
        match clipboard.read_text_future().await {
            Ok(Some(text)) if !text.is_empty() => Some(text.to_string()),
            _ => None,
        }
    };
    if formats.contain_mime_type(HTML) && (plain || !picture) {
        let html = read(clipboard, HTML, MAX_CLIPBOARD_HTML).await.as_deref().and_then(clipboard_html);
        let plain_text = text().await;
        return match (html, plain_text) {
            (Some(html), plain_text) => Ok(ClipboardContent::Html { html, plain_text }),
            (None, Some(text)) => Ok(ClipboardContent::Text(text)),
            (None, None) => Err("this computer's formatted text is too large to send".into()),
        };
    }
    if picture {
        if formats.contain_mime_type(PNG)
            && let Some(png) = read(clipboard, PNG, MAX_CLIPBOARD_PNG).await
        {
            return Ok(ClipboardContent::Png(png));
        }
        return match clipboard.read_texture_future().await {
            Ok(Some(texture)) => Ok(ClipboardContent::Png(texture.save_to_png_bytes().to_vec())),
            _ => Err("this computer's picture can't be read".into()),
        };
    }
    text().await.map(ClipboardContent::Text).ok_or_else(|| "this computer's clipboard has nothing to send".into())
}

/// Up to `limit` bytes of one type, or None if there are more or it can't be read.
async fn read(clipboard: &gdk::Clipboard, mime: &str, limit: usize) -> Option<Vec<u8>> {
    let (stream, _) = clipboard.read_future(&[mime], glib::Priority::DEFAULT).await.ok()?;
    let mut bytes = Vec::new();
    loop {
        let chunk = stream.read_bytes_future(64 * 1024, glib::Priority::DEFAULT).await.ok()?;
        if chunk.is_empty() {
            return Some(bytes);
        }
        if bytes.len() + chunk.len() > limit {
            let _ = stream.close_future(glib::Priority::DEFAULT).await;
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
}

/// Puts the host's copy on this computer's clipboard, offering each type it has: other apps
/// paste formatted text as formatted text and a picture as a picture.
pub(crate) fn set_local(clipboard: &gdk::Clipboard, content: ClipboardContent) -> Result<(), String> {
    match content {
        ClipboardContent::Text(text) => clipboard.set_text(&text),
        ClipboardContent::Png(png) => {
            let texture = gdk::Texture::from_bytes(&glib::Bytes::from_owned(png))
                .map_err(|e| format!("the host's picture can't be shown: {e}"))?;
            clipboard.set_texture(&texture);
        }
        ClipboardContent::Html { html, plain_text } => {
            let mut types = vec![gdk::ContentProvider::for_bytes(HTML, &glib::Bytes::from_owned(html.into_bytes()))];
            if let Some(text) = plain_text {
                types.push(gdk::ContentProvider::for_value(&text.to_value()));
            }
            clipboard.set_content(Some(&gdk::ContentProvider::new_union(&types)))
                .map_err(|e| format!("this computer's clipboard refused it: {e}"))?;
        }
    }
    Ok(())
}
