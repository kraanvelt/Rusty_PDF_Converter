//! A separate, single-document window. Only the worker owns the WinRT PDF.
//! Win32 messages change the view without waiting on the next render.
use super::*;
use crate::{association, isolate, isolate::Task, render};

const FILE: i32 = 301;
const PREV: i32 = 302;
const NEXT: i32 = 303;
const NUMBER: i32 = 304;
const TOTAL: i32 = 305;
const LESS: i32 = 306;
const MORE: i32 = 307;
const PERCENT: i32 = 308;
const FIT: i32 = 309;
const WIDTH: i32 = 310;
const TURN: i32 = 311;
pub(super) const EXPORT: i32 = 312;
const MENU: i32 = 313;
const STATUS: i32 = 314;
const SET_DEFAULT: i32 = 321;
const CONVERTER: i32 = 322;
const FIRST: i32 = 323;
const LAST: i32 = 324;
const BAR: i32 = 60;
const FOOT: i32 = 46;
const QUERY: i32 = 315;
const FIND: i32 = 316;
const FOCUS_FIND: i32 = 317;
const SIGNAL: u32 = WM_APP + 17;
const FORMATS: [(&str, &str); 7] = [
    ("png", "PNG"),
    ("jpg", "JPEG"),
    ("docx", "Word document"),
    ("pptx", "PowerPoint with editable text"),
    ("pptx-image", "PowerPoint as pictures"),
    ("txt", "Text"),
    ("html", "Web page"),
];
const BUTTONS: &[(i32, &str)] = &[
    (FILE, "Open…"),
    (PREV, "‹"),
    (NEXT, "›"),
    (LESS, "−"),
    (MORE, "+"),
    (FIT, "Fit page"),
    (WIDTH, "Fit width"),
    (TURN, "↻"),
    (EXPORT, "Export…"),
    (MENU, "•••"),
    (FIND, "Find next"),
];

pub(super) fn pick(lang: &str) -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title(tr(lang, "Select a PDF"))
        .add_filter("PDF", &["pdf"])
        .pick_file()
}
pub(super) fn launch(path: &Path, export: bool) -> Result<()> {
    Command::new(env::current_exe()?)
        .arg(if export { "--export-dialog" } else { "--read" })
        .arg(path)
        .spawn()?;
    Ok(())
}

#[derive(Clone, Copy, Serialize, Deserialize)]
enum Zoom {
    Page,
    Width,
    Scale(f64),
}
#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) struct Request {
    id: u64,
    page: u32,
    zoom: Zoom,
    rotation: u8,
    area: (i32, i32),
    dpi: i32,
}
struct Frame {
    width: i32,
    height: i32,
    scale: f64,
    pixels: Vec<u8>,
}
fn raster(doc: &render::Document, q: Request) -> Result<Frame> {
    let (w, h) = doc.size(q.page)?;
    ensure!(
        w.is_finite() && h.is_finite() && w > 0. && h > 0.,
        "Invalid page dimensions"
    );
    let (x, y) = if q.rotation % 2 == 1 { (h, w) } else { (w, h) };
    let device = q.dpi as f64 / 96.;
    let factor = match q.zoom {
        Zoom::Page => (q.area.0 as f64 / x).min(q.area.1 as f64 / y),
        Zoom::Width => q.area.0 as f64 / x,
        Zoom::Scale(scale) => scale * device,
    };
    let limit = (30_000_000.0 / (w * h)).sqrt().min(15_800. / w.max(h));
    let width = (factor.min(limit) * w).floor().max(1.) as u32;
    let rgb = doc.render(q.page, width)?;
    let scale = rgb.width() as f64 / w / device;
    let rgb = match q.rotation {
        1 => image::imageops::rotate90(&rgb),
        2 => image::imageops::rotate180(&rgb),
        3 => image::imageops::rotate270(&rgb),
        _ => rgb,
    };
    let mut pixels = Vec::with_capacity(rgb.len() / 3 * 4);
    for px in rgb.as_raw().chunks_exact(3) {
        pixels.extend_from_slice(&[px[2], px[1], px[0], 0]);
    }
    Ok(Frame {
        width: rgb.width() as _,
        height: rgb.height() as _,
        scale,
        pixels,
    })
}
enum Response {
    Loaded(u32),
    Page(u64, Result<Frame>),
    Failed(String),
    Exported(Result<PathBuf>),
    Matches(String, Result<Vec<u32>>),
}
fn notify(w: usize, tx: &Sender<Response>, r: Response) {
    if tx.send(r).is_ok() {
        unsafe {
            PostMessageW(w as HWND, SIGNAL, 0, 0);
        }
    }
}
pub(crate) fn render_page(path: &Path, q: Request) -> Result<Vec<u8>> {
    let f = raster(&render::Document::open(path)?, q)?;
    let mut out = Vec::with_capacity(16 + f.pixels.len());
    out.extend(f.width.to_le_bytes());
    out.extend(f.height.to_le_bytes());
    out.extend(f.scale.to_le_bytes());
    out.extend(f.pixels);
    Ok(out)
}
fn safe_frame(mut bytes: Vec<u8>) -> Result<Frame> {
    ensure!(bytes.len() >= 16, "Cannot display page");
    let width = i32::from_le_bytes(bytes[0..4].try_into()?);
    let height = i32::from_le_bytes(bytes[4..8].try_into()?);
    let scale = f64::from_le_bytes(bytes[8..16].try_into()?);
    ensure!(
        (1..=16384).contains(&width)
            && (1..=16384).contains(&height)
            && scale.is_finite()
            && scale > 0.
            && bytes.len() == 16 + width as usize * height as usize * 4,
        "Cannot display page"
    );
    bytes.drain(..16);
    Ok(Frame {
        width,
        height,
        scale,
        pixels: bytes,
    })
}
fn worker(w: usize, path: PathBuf, rx: Receiver<Request>, tx: Sender<Response>) {
    let stop = AtomicBool::new(false);
    let open = || -> Result<(File, u32)> {
        let keep = guard::pdf_file(&path)?;
        let count = u32::from_le_bytes(
            isolate::read(Task::Count(path.clone()), &stop)?
                .as_slice()
                .try_into()?,
        );
        ensure!((1..=guard::MAX_PAGES).contains(&count), "Cannot open PDF");
        Ok((keep, count))
    };
    let (_keep, count) = match open() {
        Ok(doc) => doc,
        Err(e) => {
            notify(w, &tx, Response::Failed(e.to_string()));
            return;
        }
    };
    notify(w, &tx, Response::Loaded(count));
    while let Ok(mut q) = rx.recv() {
        // A burst of window resizes or zoom clicks needs only the last frame.
        while let Ok(latest) = rx.try_recv() {
            q = latest;
        }
        let result = isolate::read(Task::Page(path.clone(), q), &stop).and_then(safe_frame);
        notify(w, &tx, Response::Page(q.id, result));
    }
}
#[derive(Default)]
struct Canvas {
    frame: Option<Frame>,
    offset: (i32, i32),
    drag: Option<(i32, i32)>,
}
impl Canvas {
    fn clamp(&mut self, w: HWND) {
        if let Some(f) = &self.frame {
            let (width, height) = area(w);
            let a = ((f.width - width + 1) / 2).max(0);
            let b = ((f.height - height + 1) / 2).max(0);
            self.offset = (self.offset.0.clamp(-a, a), self.offset.1.clamp(-b, b));
        }
    }
    fn pan(&mut self, w: HWND, dx: i32, dy: i32) -> bool {
        let old = self.offset;
        self.offset = (old.0 + dx, old.1 + dy);
        self.clamp(w);
        if old == self.offset {
            return false;
        }
        unsafe {
            InvalidateRect(w, null(), 0);
        }
        true
    }
    fn draw(&self, w: HWND, dc: HDC) {
        unsafe {
            let mut r = client(w);
            let top = size(w, BAR);
            let bottom = r.bottom - size(w, FOOT);
            let fill = |rect: &RECT, color| {
                SetDCBrushColor(dc, color);
                FillRect(dc, rect, GetStockObject(DC_BRUSH));
            };
            fill(&RECT { bottom: top, ..r }, BACK);
            fill(&RECT { top: bottom, ..r }, BACK);
            r.top = top;
            r.bottom = bottom;
            IntersectClipRect(dc, 0, top, r.right, bottom);
            if let Some(f) = &self.frame {
                let x = (r.right - f.width) / 2 + self.offset.0;
                let y = (top + bottom - f.height) / 2 + self.offset.1;
                let mut info = BITMAPINFO::default();
                info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as _;
                info.bmiHeader.biWidth = f.width;
                info.bmiHeader.biHeight = -f.height;
                info.bmiHeader.biPlanes = 1;
                info.bmiHeader.biBitCount = 32;
                StretchDIBits(
                    dc,
                    x,
                    y,
                    f.width,
                    f.height,
                    0,
                    0,
                    f.width,
                    f.height,
                    f.pixels.as_ptr().cast(),
                    &info,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                );
                ExcludeClipRect(dc, x, y, x + f.width, y + f.height);
                let shadow = RECT {
                    left: x - 1,
                    top: y - 1,
                    right: x + f.width + size(w, 2),
                    bottom: y + f.height + size(w, 3),
                };
                fill(&shadow, 0xC9C1BA);
                ExcludeClipRect(dc, shadow.left, shadow.top, shadow.right, shadow.bottom);
            }
            fill(&r, 0xEEE9E5);
        }
    }
}
fn area(w: HWND) -> (i32, i32) {
    let r = client(w);
    (
        (r.right - size(w, 38)).max(1),
        (r.bottom - size(w, BAR + FOOT + 38)).max(1),
    )
}
thread_local! {
    static VIEW:RefCell<Canvas>=RefCell::default();
    static EVENTS:RefCell<VecDeque<Event>>=const {RefCell::new(VecDeque::new())};
}
enum Event {
    Cmd(i32),
    Resize,
    Wheel(i32, bool),
    Drop(PathBuf),
    Close,
}
fn post(e: Event) {
    EVENTS.with_borrow_mut(|q| q.push_back(e));
}

unsafe extern "system" fn window(w: HWND, m: u32, wp: usize, lp: isize) -> isize {
    unsafe {
        match m {
            WM_COMMAND if wp >> 16 == BN_CLICKED as usize => post(Event::Cmd((wp & 65535) as i32)),
            WM_SIZE if wp != SIZE_MINIMIZED as usize => post(Event::Resize),
            WM_DPICHANGED => {
                let r = &*(lp as *const RECT);
                SetWindowPos(
                    w,
                    null_mut(),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                post(Event::Resize);
            }
            WM_GETMINMAXINFO => {
                let min = &mut *(lp as *mut MINMAXINFO);
                min.ptMinTrackSize.x = size(w, 670);
                min.ptMinTrackSize.y = size(w, 365);
            }
            WM_ERASEBKGND => return 1,
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(w, &mut paint);
                VIEW.with_borrow(|v| v.draw(w, dc));
                EndPaint(w, &paint);
            }
            WM_DRAWITEM if wp != 0 => {
                paint_button(&*(lp as *const DRAWITEMSTRUCT));
                return 1;
            }
            WM_CTLCOLORSTATIC => {
                let dc = wp as HDC;
                SetBkColor(dc, BACK);
                SetDCBrushColor(dc, BACK);
                SetTextColor(dc, INK);
                return GetStockObject(DC_BRUSH) as _;
            }
            WM_MOUSEWHEEL => post(Event::Wheel(
                (wp >> 16) as i16 as i32,
                GetKeyState(VK_CONTROL as i32) < 0,
            )),
            WM_LBUTTONDOWN => {
                SetFocus(w);
                SetCapture(w);
                VIEW.with_borrow_mut(|v| v.drag = Some(coords(lp)));
            }
            WM_MOUSEMOVE if GetCapture() == w => {
                let (x, y) = coords(lp);
                VIEW.with_borrow_mut(|v| {
                    if let Some((a, b)) = v.drag.replace((x, y)) {
                        v.pan(w, x - a, y - b);
                    }
                });
            }
            WM_LBUTTONUP if GetCapture() == w => {
                ReleaseCapture();
            }
            WM_CAPTURECHANGED => VIEW.with_borrow_mut(|v| v.drag = None),
            WM_DROPFILES => {
                let drop = wp as HDROP;
                let len = DragQueryFileW(drop, 0, null_mut(), 0);
                let mut path = vec![0; len as usize + 1];
                DragQueryFileW(drop, 0, path.as_mut_ptr(), len + 1);
                DragFinish(drop);
                let path = PathBuf::from(String::from_utf16_lossy(&path[..len as usize]));
                if ext(&path) == "pdf" {
                    post(Event::Drop(path));
                }
            }
            WM_CLOSE => post(Event::Close),
            WM_DESTROY => PostQuitMessage(0),
            SIGNAL => {}
            _ => return DefWindowProcW(w, m, wp, lp),
        };
        0
    }
}
fn coords(lp: isize) -> (i32, i32) {
    (lp as i16 as i32, (lp >> 16) as i16 as i32)
}

struct Reader {
    w: HWND,
    path: PathBuf,
    lang: String,
    pages: u32,
    page: u32,
    zoom: Zoom,
    rotation: u8,
    seq: u64,
    tx: Sender<Request>,
    rx: Receiver<Response>,
    response: Sender<Response>,
    pending: bool,
    export_dialog: bool,
    cancel: Option<Arc<AtomicBool>>,
    closing: bool,
    font: HFONT,
    dpi: i32,
    last_area: (i32, i32),
    status: String,
    search: Option<Arc<AtomicBool>>,
    query: String,
    matches: Vec<u32>,
    symbols: HFONT,
}
impl Reader {
    fn t(&self, key: &str) -> String {
        tr(&self.lang, key)
    }
    fn h(&self, id: i32) -> HWND {
        ctl(self.w, id)
    }
    fn alert(&self, body: &str, flag: u32) -> i32 {
        unsafe { MessageBoxW(self.w, wide(body).as_ptr(), wide(APP_NAME).as_ptr(), flag) }
    }
    fn layout(&mut self) {
        let w = self.w;
        let d = dpi(w);
        let unit = |n| size(w, n);
        let r = client(w);
        let width = r.right * 96 / d;
        let height = r.bottom * 96 / d;
        let compact = width < 865;
        let place = |id, x, y, a, b| pos(ctl(w, id), unit(x), unit(y), unit(a), unit(b));
        if self.dpi != d {
            unsafe {
                let font = CreateFontW(
                    -unit(14),
                    0,
                    0,
                    0,
                    500,
                    0,
                    0,
                    0,
                    1,
                    0,
                    0,
                    5,
                    0,
                    wide("Segoe UI").as_ptr(),
                );
                let symbols = CreateFontW(
                    -unit(21),
                    0,
                    0,
                    0,
                    500,
                    0,
                    0,
                    0,
                    1,
                    0,
                    0,
                    5,
                    0,
                    wide("Segoe UI Symbol").as_ptr(),
                );
                for id in FILE..=FIND {
                    let face = if matches!(id, PREV | NEXT | LESS | MORE | TURN) {
                        symbols
                    } else {
                        font
                    };
                    send(self.h(id), WM_SETFONT, face as usize, 1);
                }
                if !self.font.is_null() {
                    DeleteObject(self.font);
                }
                if !self.symbols.is_null() {
                    DeleteObject(self.symbols);
                }
                self.symbols = symbols;
                self.font = font;
                self.dpi = d;
            }
        }
        let file_width = if compact { 80 } else { 110 };
        place(FILE, 12, 12, file_width, 36);
        let mut x = file_width + 26;
        for (id, a) in [
            (PREV, 33),
            (NUMBER, 51),
            (TOTAL, 56),
            (NEXT, 33),
            (LESS, 33),
            (PERCENT, 54),
            (MORE, 33),
        ] {
            let (top, h) = match id {
                NUMBER => (18, 24),
                TOTAL | PERCENT => (20, 25),
                _ => (12, 36),
            };
            place(id, x, top, a, h);
            x += a + 4;
            if id == NEXT {
                x += 10;
            }
        }
        let export_width = if compact { 100 } else { 126 };
        let right = width - 58 - export_width;
        place(MENU, width - 49, 12, 37, 36);
        place(EXPORT, right, 12, export_width, 36);
        let gap = ((right - x - 65) / 2).min(130);
        for id in [FIT, WIDTH] {
            show(self.h(id), !compact);
            if !compact {
                place(id, x + 6, 12, gap, 36);
                x += gap + 5;
            }
        }
        place(TURN, x + 8, 12, 38, 36);
        let query_width = if compact { 156 } else { 226 };
        place(STATUS, 16, height - 32, width - query_width - 170, 23);
        place(
            QUERY,
            width - query_width - 139,
            height - 35,
            query_width,
            25,
        );
        place(FIND, width - 132, height - 38, 120, 31);
        VIEW.with_borrow_mut(|v| v.clamp(w));
        unsafe {
            InvalidateRect(w, null(), 0);
        }
        let a = area(w);
        if a != self.last_area {
            self.last_area = a;
            if self.pages > 0 && !matches!(self.zoom, Zoom::Scale(_)) {
                self.request(false);
            }
        }
    }
    fn refresh(&self) {
        let busy = self.cancel.is_some();
        enable(self.h(QUERY), self.pages > 0);
        enable(self.h(FIND), self.pages > 0 && self.search.is_none());
        for id in PREV..=EXPORT {
            enable(
                self.h(id),
                self.pages > 0
                    && match id {
                        PREV => self.page > 0,
                        NEXT => self.page + 1 < self.pages,
                        _ => true,
                    },
            );
        }
        set(
            self.h(EXPORT),
            &self.t(if busy { "Cancel" } else { "Export…" }),
        );
        if self.pages > 0 {
            set(self.h(NUMBER), &(self.page + 1).to_string());
            set(self.h(TOTAL), &format!("{} {}", self.t("of"), self.pages));
        }
        let note = if busy {
            self.t("Exporting…")
        } else if self.pending || self.search.is_some() {
            self.t("Loading…")
        } else if !self.status.is_empty() {
            self.status.clone()
        } else {
            format!(
                "{} {} / {}     ·     {}",
                self.t("Page"),
                self.page + 1,
                self.pages,
                self.path.file_name().unwrap_or_default().to_string_lossy()
            )
        };
        let note = if self.query.is_empty()
            || self.matches.is_empty()
            || busy
            || self.pending
            || !self.status.is_empty()
        {
            note
        } else if let Some(i) = self.matches.iter().position(|p| *p == self.page) {
            format!(
                "{note}     ·     {}   {} / {}",
                self.t("Find text"),
                i + 1,
                self.matches.len()
            )
        } else {
            note
        };
        set(self.h(STATUS), &note);
    }
    fn request(&mut self, clear: bool) {
        if self.pages == 0 {
            return;
        }
        self.seq += 1;
        self.status.clear();
        self.pending = true;
        if clear {
            VIEW.with_borrow_mut(|v| *v = Canvas::default());
            unsafe {
                InvalidateRect(self.w, null(), 0);
            }
        }
        let q = Request {
            id: self.seq,
            page: self.page,
            zoom: self.zoom,
            area: area(self.w),
            dpi: dpi(self.w),
            rotation: self.rotation,
        };
        if self.tx.send(q).is_err() {
            self.pending = false;
            self.status = self.t("Cannot display page");
        }
        self.refresh();
    }
    fn update(&mut self, r: Response) {
        match r {
            Response::Loaded(n) => {
                self.pages = n;
                self.request(true);
            }
            Response::Failed(e) => {
                self.pending = false;
                self.status = format!("{}  ·  {}", self.t("Cannot open PDF"), self.t(&e));
                self.refresh();
            }
            Response::Page(id, result) => {
                if id != self.seq {
                    return;
                }
                self.pending = false;
                match result {
                    Ok(f) => {
                        set(self.h(PERCENT), &format!("{:.0}%", f.scale * 100.));
                        VIEW.with_borrow_mut(|v| {
                            let y = if v.frame.is_none() {
                                i32::MAX
                            } else {
                                v.offset.1
                            };
                            v.frame = Some(f);
                            v.offset.1 = y;
                            v.clamp(self.w);
                        });
                    }
                    Err(e) => {
                        self.status = format!(
                            "{}  ·  {}",
                            self.t("Cannot display page"),
                            self.t(&e.to_string())
                        )
                    }
                }
                self.refresh();
                unsafe {
                    InvalidateRect(self.w, null(), 0);
                }
                if std::mem::take(&mut self.export_dialog) {
                    post(Event::Cmd(EXPORT));
                }
            }
            Response::Matches(query, result) => {
                self.search = None;
                if text(self.h(QUERY)).trim() != query {
                    self.refresh();
                    return;
                }
                match result {
                    Ok(v) => {
                        self.matches = v;
                        self.query = query;
                        self.jump_match(true);
                    }
                    Err(e) => {
                        self.status = self.t(&e.to_string());
                        self.refresh();
                    }
                }
            }
            Response::Exported(res) => {
                self.cancel = None;
                if self.closing {
                    post(Event::Close);
                    return;
                }
                match res {
                    Ok(path) => {
                        self.status =
                            format!("{}  ·  {}", self.t("Export complete"), path.display());
                        self.refresh();
                        if self.alert(
                            &format!("{}\n\n{}", self.status, self.t("Open output folder?")),
                            MB_YESNO | MB_ICONINFORMATION,
                        ) == IDYES
                        {
                            if path.is_dir() {
                                open_file(&path);
                            } else {
                                reveal(&path);
                            }
                        }
                    }
                    Err(e) if e.to_string() == "Cancelled" => self.status = self.t("Cancelled"),
                    Err(e) => {
                        self.status =
                            format!("{}  ·  {}", self.t("Export failed"), self.t(&e.to_string()));
                        self.alert(&self.status, MB_OK | MB_ICONERROR);
                    }
                }
                self.refresh();
            }
        }
    }
    fn goto(&mut self, n: u32) {
        if n < self.pages && n != self.page {
            self.page = n;
            self.request(true);
        } else {
            self.refresh();
        }
    }
    fn wheel(&mut self, delta: i32, ctrl: bool) {
        if ctrl {
            self.command(if delta > 0 { MORE } else { LESS });
            return;
        }
        let dy = (delta * size(self.w, 84)) / 120;
        if !self.pending && dy != 0 && !VIEW.with_borrow_mut(|v| v.pan(self.w, 0, dy)) {
            self.command(if delta > 0 { PREV } else { NEXT });
        }
    }
    fn popup(&self, owner: i32, items: &[(i32, String)]) -> i32 {
        unsafe {
            let m = CreatePopupMenu();
            if m.is_null() {
                return 0;
            }
            for (id, name) in items {
                AppendMenuW(
                    m,
                    if *id == 0 { MF_SEPARATOR } else { MF_STRING },
                    *id as usize,
                    wide(name).as_ptr(),
                );
            }
            let mut rect = RECT::default();
            GetWindowRect(self.h(owner), &mut rect);
            let cmd = TrackPopupMenu(
                m,
                TPM_RETURNCMD | TPM_RIGHTALIGN | TPM_RIGHTBUTTON,
                rect.right,
                rect.bottom,
                0,
                self.w,
                null(),
            );
            DestroyMenu(m);
            cmd
        }
    }
    fn export(&mut self) {
        if let Some(stop) = &self.cancel {
            stop.store(true, Ordering::Release);
            return;
        }
        if self.pages == 0 {
            return;
        }
        let labels = FORMATS
            .iter()
            .enumerate()
            .map(|(i, (format, label))| {
                let title = if i < 2 {
                    label.to_string()
                } else {
                    format!("{}  (.{})", self.t(label), crate::export_extension(format))
                };
                (i as i32 + 1, title)
            })
            .collect::<Vec<_>>();
        let choice = self.popup(EXPORT, &labels);
        if choice <= 0 {
            return;
        }
        let format = FORMATS[(choice - 1) as usize].0;
        let Some(folder) = rfd::FileDialog::new()
            .set_title(self.t("Save in folder"))
            .set_directory(self.path.parent().unwrap_or(Path::new(".")))
            .pick_folder()
        else {
            return;
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Some(cancel.clone());
        self.refresh();
        let input = self.path.clone();
        let sender = self.response.clone();
        let w = self.w as usize;
        thread::spawn(move || {
            let result =
                std::panic::catch_unwind(|| isolate::convert(&input, &folder, format, &cancel))
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("Export failed")));
            notify(w, &sender, Response::Exported(result));
        });
    }
    fn jump_match(&mut self, include_current: bool) {
        self.status.clear();
        if let Some(&first) = self.matches.first() {
            let start = self.page + u32::from(!include_current);
            let n = self
                .matches
                .iter()
                .find(|&&p| p >= start)
                .copied()
                .unwrap_or(first);
            self.goto(n);
        } else {
            self.status = self.t("No matches");
            self.refresh();
        }
    }
    fn find(&mut self) {
        if self.pages == 0 || self.search.is_some() {
            return;
        }
        let needle = text(self.h(QUERY)).trim().to_owned();
        if needle.is_empty() {
            self.query.clear();
            self.matches.clear();
            self.status.clear();
            self.refresh();
            unsafe {
                SetFocus(self.h(QUERY));
            }
        } else if needle == self.query {
            self.jump_match(false);
        } else {
            self.query.clear();
            self.matches.clear();
            self.status.clear();
            let stop = Arc::new(AtomicBool::new(false));
            self.search = Some(stop.clone());
            self.refresh();
            let path = self.path.clone();
            let sender = self.response.clone();
            let w = self.w as usize;
            thread::spawn(move || {
                let result = std::panic::catch_unwind(|| {
                    isolate::read(Task::Find(path, needle.clone()), &stop)
                        .and_then(|bytes| Ok(serde_json::from_slice::<Vec<u32>>(&bytes)?))
                })
                .unwrap_or_else(|_| Err(anyhow::anyhow!("This PDF is damaged.")));
                notify(w, &sender, Response::Matches(needle, result));
            });
        }
    }
    fn command(&mut self, id: i32) {
        match id {
            FIND => self.find(),
            FOCUS_FIND => {
                unsafe {
                    SetFocus(self.h(QUERY));
                }
                send(self.h(QUERY), EM_SETSEL, 0, -1);
            }
            FILE => {
                if let Some(p) = pick(&self.lang) {
                    post(Event::Drop(p));
                }
            }
            CONVERTER => {
                let _ = env::current_exe().and_then(|e| Command::new(e).spawn());
            }
            MENU => {
                let mut menu = vec![(CONVERTER, self.t("Open converter")), (0, String::new())];
                for (id, label, key) in [
                    (FIT, "Fit page", "Ctrl+0"),
                    (WIDTH, "Fit width", "Ctrl+1"),
                    (TURN, "Rotate", "Ctrl+R"),
                    (FOCUS_FIND, "Find text", "Ctrl+F"),
                    (0, "", ""),
                    (SET_DEFAULT, "Make default…", ""),
                ] {
                    menu.push((id, format!("{}\t{key}", self.t(label))));
                }
                let action = self.popup(MENU, &menu);
                if action != 0 {
                    post(Event::Cmd(action));
                }
            }
            SET_DEFAULT => {
                match association::register() {
                    Ok(()) => {
                        self.alert(&self.t("Open Windows Default apps and choose Rusty PDF Converter for .pdf files."),MB_OK|MB_ICONINFORMATION);
                        unsafe {
                            ShellExecuteW(self.w,wide("open").as_ptr(),wide("ms-settings:defaultapps?registeredAppUser=Rusty%20PDF%20Converter").as_ptr(),null(),null(),SW_SHOWNORMAL);
                        }
                    }
                    Err(e) => {
                        self.alert(&e.to_string(), MB_OK | MB_ICONERROR);
                    }
                }
            }
            EXPORT => self.export(),
            _ if self.pages == 0 => {}
            PREV => self.goto(self.page.saturating_sub(1)),
            NEXT => self.goto(self.page + 1),
            FIRST => self.goto(0),
            LAST => self.goto(self.pages - 1),
            NUMBER => {
                let page = text(self.h(NUMBER)).trim().parse::<u32>().unwrap_or(0);
                self.goto(page.wrapping_sub(1));
                unsafe {
                    SetFocus(self.w);
                }
            }
            TURN => {
                self.rotation = (self.rotation + 1) % 4;
                self.request(true);
            }
            FIT | WIDTH | LESS | MORE => {
                self.zoom = match id {
                    FIT => Zoom::Page,
                    WIDTH => Zoom::Width,
                    _ => {
                        let current = match self.zoom {
                            Zoom::Scale(s) => s,
                            _ => VIEW.with_borrow(|v| v.frame.as_ref().map_or(1., |f| f.scale)),
                        };
                        Zoom::Scale((current * if id == MORE { 1.25 } else { 0.8 }).clamp(0.05, 8.))
                    }
                };
                VIEW.with_borrow_mut(|v| v.offset = (0, if id == WIDTH { i32::MAX } else { 0 }));
                self.request(false);
            }
            _ => {}
        }
    }
}

impl Reader {
    fn shortcut(&self, msg: &MSG) -> bool {
        if msg.message != WM_KEYDOWN {
            return false;
        }
        let ctrl = unsafe { GetKeyState(VK_CONTROL as i32) } < 0;
        let editing = unsafe { GetFocus() } == self.h(NUMBER);
        let finding = unsafe { GetFocus() } == self.h(QUERY);
        let cmd = match msg.wParam as u16 {
            70 if ctrl => FOCUS_FIND,
            VK_F3 => FIND,
            VK_RETURN if finding => FIND,
            VK_ESCAPE if finding => {
                set(self.h(QUERY), "");
                post(Event::Cmd(FIND));
                return true;
            }
            _ if finding && !ctrl => return false,
            79 if ctrl => FILE,
            69 if ctrl => EXPORT,
            82 if ctrl => TURN,
            48 if ctrl => FIT,
            49 if ctrl => WIDTH,
            87 if ctrl => {
                post(Event::Close);
                return true;
            }
            71 if ctrl => {
                unsafe {
                    SetFocus(self.h(NUMBER));
                }
                send(self.h(NUMBER), EM_SETSEL, 0, -1);
                return true;
            }
            VK_RETURN if editing => NUMBER,
            VK_ESCAPE if editing => {
                self.refresh();
                unsafe {
                    SetFocus(self.w);
                }
                return true;
            }
            VK_ESCAPE if self.cancel.is_some() => EXPORT,
            _ if editing => return false,
            VK_LEFT | VK_PRIOR => PREV,
            VK_RIGHT | VK_NEXT => NEXT,
            VK_HOME => FIRST,
            VK_END => LAST,
            VK_DOWN | VK_UP => {
                post(Event::Wheel(
                    if msg.wParam as u16 == VK_DOWN {
                        -120
                    } else {
                        120
                    },
                    false,
                ));
                return true;
            }
            VK_OEM_PLUS | VK_ADD => MORE,
            VK_OEM_MINUS | VK_SUBTRACT => LESS,
            _ => return false,
        };
        post(Event::Cmd(cmd));
        true
    }
    fn run(&mut self) {
        let mut msg = MSG::default();
        loop {
            while let Ok(response) = self.rx.try_recv() {
                self.update(response);
            }
            while let Some(e) = EVENTS.with_borrow_mut(|q| q.pop_front()) {
                match e {
                    Event::Resize => self.layout(),
                    Event::Drop(path) => {
                        if let Err(e) = launch(&path, false) {
                            self.alert(&e.to_string(), MB_OK | MB_ICONERROR);
                        }
                    }
                    Event::Cmd(id) => self.command(id),
                    Event::Wheel(delta, ctrl) => self.wheel(delta, ctrl),
                    Event::Close => {
                        if let Some(stop) = &self.cancel {
                            self.closing = true;
                            stop.store(true, Ordering::Release);
                        } else {
                            unsafe {
                                DestroyWindow(self.w);
                            }
                            return;
                        }
                    }
                }
            }
            if unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } <= 0 {
                break;
            }
            if self.shortcut(&msg) {
                continue;
            }
            unsafe {
                if IsDialogMessageW(self.w, &msg) == 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }
}
pub(crate) fn start(path: Option<PathBuf>, export_dialog: bool) -> Result<()> {
    let lang = settings().language;
    let Some(path) = path.or_else(|| pick(&lang)) else {
        return Ok(());
    };
    let path = guard::local_path(&path).unwrap_or(path);
    unsafe {
        let com = windows_sys::Win32::System::Com::CoInitializeEx(null(), 2);
        let inst = GetModuleHandleW(null());
        let name = wide("RustyPDFReader");
        let class = WNDCLASSW {
            lpfnWndProc: Some(window),
            hInstance: inst,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hIcon: LoadIconW(inst, 1 as _),
            lpszClassName: name.as_ptr(),
            ..Default::default()
        };
        ensure!(RegisterClassW(&class) != 0, "Cannot register PDF reader");
        let title = format!(
            "{}  —  {APP_NAME}",
            path.file_name().unwrap_or_default().to_string_lossy()
        );
        let w = CreateWindowExW(
            WS_EX_ACCEPTFILES,
            name.as_ptr(),
            wide(&title).as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1060,
            780,
            null_mut(),
            null_mut(),
            inst,
            null(),
        );
        ensure!(!w.is_null(), "Cannot open PDF reader");
        let mut desk = RECT::default();
        SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut desk as *mut _ as _, 0);
        let width = size(w, 1110).min(desk.right - desk.left);
        let height = size(w, 850).min(desk.bottom - desk.top);
        SetWindowPos(
            w,
            null_mut(),
            (desk.left + desk.right - width) / 2,
            (desk.top + desk.bottom - height) / 2,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        for &(id, label) in BUTTONS {
            let button = ctrl(w, id, "Button", WS_TABSTOP | BS_OWNERDRAW as u32)?;
            set(button, &tr(&lang, label));
        }
        let field = ctrl(
            w,
            NUMBER,
            "Edit",
            WS_TABSTOP | WS_BORDER | ES_CENTER as u32 | ES_NUMBER as u32,
        )?;
        send(field, EM_SETLIMITTEXT, 9, 0);
        let query = ctrl(
            w,
            QUERY,
            "Edit",
            WS_TABSTOP | WS_BORDER | ES_AUTOHSCROLL as u32,
        )?;
        send(query, EM_SETLIMITTEXT, 256, 0);
        send(
            query,
            EM_SETCUEBANNER,
            1,
            wide(&format!("{}   (Ctrl+F)", tr(&lang, "Find text"))).as_ptr() as _,
        );
        for id in [PERCENT, TOTAL, STATUS] {
            ctrl(
                w,
                id,
                "Static",
                SS_NOPREFIX | SS_ENDELLIPSIS | if id == STATUS { SS_LEFT } else { SS_CENTER },
            )?;
        }
        let (tx, requests) = mpsc::channel();
        let (response, rx) = mpsc::channel();
        let mut app = Reader {
            w,
            path: path.clone(),
            lang,
            pages: 0,
            page: 0,
            zoom: Zoom::Page,
            rotation: 0,
            seq: 0,
            tx,
            rx,
            response: response.clone(),
            pending: true,
            export_dialog,
            cancel: None,
            closing: false,
            font: null_mut(),
            dpi: 0,
            last_area: (0, 0),
            status: String::new(),
            search: None,
            query: String::new(),
            matches: vec![],
            symbols: null_mut(),
        };
        app.layout();
        app.refresh();
        ShowWindow(w, SW_SHOWDEFAULT);
        UpdateWindow(w);
        let handle = w as usize;
        thread::spawn(move || {
            let out = response.clone();
            if std::panic::catch_unwind(|| worker(handle, path, requests, response)).is_err() {
                notify(
                    handle,
                    &out,
                    Response::Failed("Cannot display page".to_owned()),
                );
            }
        });
        app.run();
        if let Some(stop) = &app.search {
            stop.store(true, Ordering::Release);
        }
        DeleteObject(app.symbols);
        DeleteObject(app.font);
        if com >= 0 {
            windows_sys::Win32::System::Com::CoUninitialize();
        }
    }
    Ok(())
}
