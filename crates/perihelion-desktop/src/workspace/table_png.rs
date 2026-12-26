//! "Copy as PNG" of a reply's table: a web view out of sight draws the same
//! markup "Copy as HTML" gives, with no script and no network, and its picture
//! is taken.

use std::rc::Rc;
use std::time::Duration;

use gpui_kit::{AppContext as _, AsyncWindowContext, ClipboardItem, Image, ImageFormat};

use super::visuals::native;

/// Around the table, in points.
const MARGIN: u32 = 16;
/// The largest picture taken; a table beyond it is not cut off but refused.
const MAX_WIDTH: u32 = 4_000;
const MAX_HEIGHT: u32 = 8_000;
/// The table's size, once the page has one.
const MEASURE: &str =
    "(t => t ? [t.offsetWidth, t.offsetHeight] : null)(document.querySelector('table'))";

/// The page to draw. `css` holds the theme's colours as variables; its rules
/// beat the light colours the markup carries for other apps.
fn document(css: &str, table: &str) -> String {
    format!(
        "<!DOCTYPE html><meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'\"><style>{css}body{{margin:0;padding:{MARGIN}px;background:var(--background);font:14px/1.5 -apple-system,sans-serif}}table{{border-collapse:collapse}}th,td{{border:1px solid var(--border)!important;color:var(--foreground)!important;max-width:420px;overflow-wrap:break-word}}th{{background:var(--muted)!important}}</style><body>{table}"
    )
}

/// Draws `table` and puts the picture on the clipboard. Says whether it did.
pub(super) async fn copy(
    table: String,
    css: String,
    dark: bool,
    cx: &mut AsyncWindowContext,
) -> bool {
    let Some(png) = render(document(&css, &table), dark, cx).await else {
        log::warn!("could not draw a table as a picture");
        return false;
    };
    let image = Image::from_bytes(ImageFormat::Png, png);
    cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_image(&image)))
        .is_ok()
}

async fn render(document: String, dark: bool, cx: &mut AsyncWindowContext) -> Option<Vec<u8>> {
    let (messages, _heard) = async_channel::bounded(1);
    let (page, _held) = native::load(document, 800, dark, messages, cx).ok()?;
    let (width, height) = measure(&page, cx).await?;
    let (width, height) = (width + 2 * MARGIN, height + 2 * MARGIN);
    if width > MAX_WIDTH || height > MAX_HEIGHT {
        return None;
    }
    page.set_bounds(native::out_of_sight(width, height)).ok()?;
    cx.background_executor().timer(native::SETTLE).await;
    let shot = crate::browser_view::visual_page::snapshot(&page, f64::from(width));
    let shot = native::timeout(native::LIMIT, shot.recv(), cx)
        .await?
        .ok()??;
    cx.background_spawn(async move {
        // All of it, or only the unsendable field inside would move.
        let shot = shot;
        crate::browser_view::png(&shot.0.TIFFRepresentation()?.to_vec())
    })
    .await
}

/// The table's size, waiting for the page to load.
async fn measure(page: &Rc<wry::WebView>, cx: &mut AsyncWindowContext) -> Option<(u32, u32)> {
    const STEP: Duration = Duration::from_millis(100);
    for _ in 0..native::LIMIT.as_millis() / STEP.as_millis() {
        cx.background_executor().timer(STEP).await;
        let (reply, answer) = async_channel::bounded(1);
        let _ = page.evaluate_script_with_callback(MEASURE, move |size| {
            let _ = reply.try_send(size);
        });
        // Asked before the page was there, the question is never answered.
        let size = native::timeout(STEP, answer.recv(), cx).await;
        if let Some(Ok(size)) = size
            && let Ok([width, height]) = serde_json::from_str::<[u32; 2]>(&size)
        {
            return Some((width, height));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_to_draw_runs_no_script_and_loads_nothing() {
        let page = document(":root{}", "<table></table>");
        assert!(page.contains("default-src 'none'"));
        assert!(!page.contains("<script"));
        assert!(page.ends_with("<body><table></table>"));
    }
}
