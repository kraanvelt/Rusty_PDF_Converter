//! Measure only locally mapped font families for editable Office text.
use crate::export::layout::Line;
use std::collections::BTreeMap;
use windows_sys::Win32::{
    Foundation::SIZE,
    Graphics::Gdi::{
        CreateCompatibleDC, CreateFontW, DeleteDC, DeleteObject, GetTextExtentPoint32W,
        GetTextMetricsW, HDC, HFONT, SelectObject, TEXTMETRICW,
    },
};

// Word and Writer use the local font metrics for a single-spaced line.
// Measure at a large fixed em size to minimize pixel rounding, then use
// Word's editable character scale to compensate for substitute faces.
pub(super) struct Metrics {
    dc: HDC,
    fonts: BTreeMap<(String, bool, bool), HFONT>,
}
impl Metrics {
    pub(super) fn new() -> Self {
        // SAFETY: the memory DC belongs only to this export thread.
        Self {
            dc: unsafe { CreateCompatibleDC(std::ptr::null_mut()) },
            fonts: BTreeMap::new(),
        }
    }

    pub(super) fn measure(&mut self, line: &Line) -> Option<(f64, f64)> {
        const EM: i32 = 1000;
        if self.dc.is_null() || self.fonts.len() > 100 {
            return None;
        }
        // layout::fonts maps incoming font names to a fixed list of system
        // families. No document font is installed, parsed or registered here.
        let key = (line.font.clone(), line.bold, line.italic);
        let handle = *self.fonts.entry(key).or_insert_with(|| {
            let name: Vec<_> = line.font.encode_utf16().chain([0]).collect();
            // SAFETY: the face name is NUL-terminated and valid for this call.
            unsafe {
                CreateFontW(
                    -EM,
                    0,
                    0,
                    0,
                    if line.bold { 700 } else { 400 },
                    u32::from(line.italic),
                    0,
                    0,
                    1,
                    0,
                    0,
                    0,
                    0,
                    name.as_ptr(),
                )
            }
        });
        if handle.is_null() {
            return None;
        }
        let text: Vec<_> = line.text.encode_utf16().collect();
        let len = i32::try_from(text.len()).ok()?;
        let mut tm = TEXTMETRICW::default();
        let mut extent = SIZE::default();
        // SAFETY: both handles outlive the selection. Both destination
        // structs and the UTF-16 slice are live for the duration of each call.
        unsafe {
            if SelectObject(self.dc, handle).is_null()
                || GetTextMetricsW(self.dc, &mut tm) == 0
                || GetTextExtentPoint32W(self.dc, text.as_ptr(), len, &mut extent) == 0
                || extent.cx <= 0
            {
                return None;
            }
        }
        let ascent = (f64::from(tm.tmAscent) + f64::from(tm.tmExternalLeading)) / f64::from(EM);
        Some((ascent.clamp(0.6, 1.3), f64::from(extent.cx) / f64::from(EM)))
    }

    pub(super) fn adjust(&mut self, line: &Line, scale: f64, size: f64) -> Option<(f64, u32)> {
        let (ascent, advance) = self.measure(line)?;
        let native = advance * size;
        let percent = (100. * line.width * scale / native).round() as u32;
        // Avoid severe distortion when an unusual encoding or a ligature
        // makes the source width unreliable.
        Some((
            ascent,
            if (60..=160).contains(&percent) {
                percent
            } else {
                100
            },
        ))
    }
}
impl Drop for Metrics {
    fn drop(&mut self) {
        // SAFETY: release the private DC before its selected font. Every
        // successfully created HFONT is owned by one map entry.
        unsafe {
            if !self.dc.is_null() {
                DeleteDC(self.dc);
            }
            for &font in self.fonts.values() {
                if !font.is_null() {
                    DeleteObject(font);
                }
            }
        }
    }
}
