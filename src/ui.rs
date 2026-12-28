//! Native Windows controls, with UI changes confined to the message thread.
//! Window callbacks queue events so a nested Windows message cannot borrow App twice.
use super::*;
pub(crate) mod reader;
use engine::{Batch, State};
use std::{
    cell::RefCell,
    collections::VecDeque,
    ptr::{null, null_mut},
    sync::mpsc::{self, Receiver, Sender},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Controls::*, HiDpi::GetDpiForWindow, Input::KeyboardAndMouse::*, Shell::*,
        WindowsAndMessaging::*,
    },
};
const READ_PDF: i32 = 147;
const EXPORT_PDF: i32 = 148;
const LIST: i32 = 100;
const ADD: i32 = 101;
const DIR: i32 = 102;
const REMOVE: i32 = 103;
const CLEAR: i32 = 104;
const UP: i32 = 105;
const DOWN: i32 = 106;
const GO: i32 = 107;
const LANG_LABEL: i32 = 108;
const LANG: i32 = 109;
const DEST: i32 = 110;
const COMBINE: i32 = 111;
const NAME: i32 = 112;
const OPEN_AFTER: i32 = 113;
const PAGE: i32 = 114;
const PICTURE: i32 = 115;
const MARGIN: i32 = 116;
const QUALITY_BOX: i32 = 117;
const ADV: i32 = 118;
const RETRY: i32 = 119;
const CLEAN: i32 = 120;
const OPEN: i32 = 121;
const FOLDER: i32 = 122;
const ORIGINAL: i32 = 123;
const PROGRESS: i32 = 124;
const NOTE: i32 = 125;
const PICK: i32 = 126;
const REVEAL: i32 = 127;
const INCLUDE: i32 = 128;
const TITLE: i32 = 130;
const EMPTY: i32 = 131;
const GUIDE: i32 = 132;
const OUTPUT: i32 = 133;
const OPT: i32 = 134;
const LABEL1: i32 = 135;
const LABEL2: i32 = 136;
const LABEL3: i32 = 137;
const LABEL4: i32 = 138;
const COUNT: i32 = 139;
const HINT: i32 = 140;
const SUB: i32 = 141;
const PANE: i32 = 142;
const ICON: i32 = 143;
const HEAD: i32 = 144;
const BACK: u32 = 0xFBF8F7;
const COPPER: u32 = 0x1F49B9;
const INK: u32 = 0x302921;
const MUTED: u32 = 0x736254;
const BTN: &[(i32, &str)] = &[
    (READ_PDF, "Read PDF…"),
    (EXPORT_PDF, "Export PDF…"),
    (ADD, "Add files…"),
    (DIR, "Add folder…"),
    (REMOVE, "Remove"),
    (CLEAR, "Clear"),
    (UP, "↑"),
    (DOWN, "↓"),
    (GO, "Convert to PDF"),
    (RETRY, "Retry failed"),
    (CLEAN, "Remove completed"),
    (OPEN, "Open PDF"),
    (FOLDER, "Show in folder"),
    (PICK, "…"),
    (ADV, "Advanced…"),
];
const STATIC: &[(i32, &str)] = &[
    (TITLE, APP_NAME),
    (LANG_LABEL, "Language"),
    (SUB, ""),
    (COUNT, ""),
    (EMPTY, "Drop files or folders here"),
    (
        GUIDE,
        "Documents, photos, spreadsheets, slides, web pages and more",
    ),
    (OUTPUT, "Output"),
    (OPT, "Options"),
    (LABEL1, "Paper"),
    (LABEL2, "Pictures"),
    (LABEL3, "Margin"),
    (LABEL4, "Quality"),
    (NOTE, ""),
    (HINT, ""),
    (HEAD, "Name"),
    (145, "Type"),
    (146, "Status"),
    (PANE, ""),
];
const CHECKS: &[(i32, &str)] = &[
    (COMBINE, "Combine everything into one PDF"),
    (OPEN_AFTER, "Open folder when finished"),
    (INCLUDE, "Include PDFs from folders"),
];
const MAP: [i32; 4] = [PAGE, PICTURE, MARGIN, QUALITY_BOX];
const INTERACTIVE: &[i32] = &[
    LANG,
    READ_PDF,
    EXPORT_PDF,
    ADD,
    DIR,
    REMOVE,
    CLEAR,
    UP,
    DOWN,
    RETRY,
    CLEAN,
    PICK,
    ADV,
    DEST,
    COMBINE,
    NAME,
    OPEN_AFTER,
    INCLUDE,
    PAGE,
    PICTURE,
    MARGIN,
    QUALITY_BOX,
];
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn ctl(w: HWND, id: i32) -> HWND {
    unsafe { GetDlgItem(w, id) }
}
fn set(h: HWND, s: &str) {
    unsafe {
        SetWindowTextW(h, wide(s).as_ptr());
    }
}
fn text(h: HWND) -> String {
    unsafe {
        let mut buf = vec![0u16; (GetWindowTextLengthW(h) + 1) as usize];
        let n = GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..n as usize])
    }
}
fn send(h: HWND, m: u32, w: usize, l: isize) -> isize {
    unsafe { SendMessageW(h, m, w, l) }
}
fn enable(h: HWND, on: bool) {
    unsafe {
        EnableWindow(h, on as i32);
    }
}
fn show(h: HWND, on: bool) {
    unsafe {
        ShowWindow(h, if on { SW_SHOWNA } else { SW_HIDE });
    }
}
fn chk(h: HWND, v: bool) {
    send(h, BM_SETCHECK, v as usize, 0);
}
fn checked(h: HWND) -> bool {
    send(h, BM_GETCHECK, 0, 0) == 1
}
fn client(h: HWND) -> RECT {
    let mut r = RECT::default();
    unsafe {
        GetClientRect(h, &mut r);
    }
    r
}
fn dpi(w: HWND) -> i32 {
    unsafe { GetDpiForWindow(w).max(96) as i32 }
}
fn size(w: HWND, v: i32) -> i32 {
    (v * dpi(w) + 48) / 96
}
fn pos(h: HWND, x: i32, y: i32, a: i32, b: i32) {
    unsafe {
        SetWindowPos(
            h,
            null_mut(),
            x,
            y,
            a.max(1),
            b.max(1),
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}
fn combo(h: HWND, values: &[String], idx: usize) {
    send(h, CB_RESETCONTENT, 0, 0);
    for t in values {
        send(h, CB_ADDSTRING, 0, wide(t).as_ptr() as _);
    }
    send(h, CB_SETCURSEL, idx, 0);
}
fn idx(h: HWND) -> usize {
    send(h, CB_GETCURSEL, 0, 0).max(0) as usize
}
fn selection(list: HWND) -> Vec<usize> {
    let mut selected = vec![];
    let mut i = -1;
    loop {
        i = send(list, LVM_GETNEXTITEM, i as _, LVNI_SELECTED as isize);
        if i < 0 {
            break;
        }
        selected.push(i as usize)
    }
    selected
}
fn select(list: HWND, i: isize, on: bool) {
    let v = LVITEMW {
        stateMask: LVIS_SELECTED,
        state: if on { LVIS_SELECTED } else { 0 },
        ..Default::default()
    };
    send(list, LVM_SETITEMSTATE, i as _, &v as *const _ as isize);
}
fn row(list: HWND, i: usize, col: i32, value: &str, insert: bool) {
    let mut buf = wide(value);
    let v = LVITEMW {
        mask: LVIF_TEXT,
        iItem: i as _,
        iSubItem: col,
        pszText: buf.as_mut_ptr(),
        ..Default::default()
    };
    send(
        list,
        if insert {
            LVM_INSERTITEMW
        } else {
            LVM_SETITEMTEXTW
        },
        i,
        &v as *const _ as _,
    );
}
fn paint_button(d: &DRAWITEMSTRUCT) {
    unsafe {
        let id = d.CtlID as i32;
        let active = matches!(id, GO | reader::EXPORT);
        let disabled = d.itemState & ODS_DISABLED != 0;
        let down = d.itemState & ODS_SELECTED != 0;
        let background = if disabled {
            0xEEEAE7
        } else if down {
            if active { 0x17358C } else { 0xDEDAD7 }
        } else if active {
            COPPER
        } else {
            0xFFFFFF
        };
        let border = if active && !disabled {
            background
        } else {
            0xE2DCD7
        };
        let mut r = d.rcItem;
        let b = CreateSolidBrush(background);
        let pen = CreatePen(PS_SOLID, 1, border);
        let ob = SelectObject(d.hDC, b);
        let op = SelectObject(d.hDC, pen);
        SetDCBrushColor(d.hDC, BACK);
        FillRect(d.hDC, &r, GetStockObject(DC_BRUSH));
        RoundRect(d.hDC, 0, 0, r.right, r.bottom, 10, 10);
        SelectObject(d.hDC, ob);
        SelectObject(d.hDC, op);
        DeleteObject(b);
        DeleteObject(pen);
        let old = SelectObject(d.hDC, send(d.hwndItem, WM_GETFONT, 0, 0) as _);
        SetBkMode(d.hDC, TRANSPARENT as _);
        SetTextColor(
            d.hDC,
            if disabled {
                0x948980
            } else if active {
                0xffffff
            } else {
                INK
            },
        );
        let title = wide(&text(d.hwndItem));
        let reading = if GetWindowLongPtrW(d.hwndItem, GWL_EXSTYLE) & WS_EX_RTLREADING as isize != 0
        {
            DT_RTLREADING
        } else {
            0
        };
        // Fit translated captions at the current monitor DPI, including the compact toolbar.
        let mut bounds = RECT::default();
        DrawTextW(
            d.hDC,
            title.as_ptr(),
            -1,
            &mut bounds,
            DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
        );
        let mut scaled = null_mut();
        let available = (r.right - 8).max(1);
        if bounds.right > available {
            let mut info = LOGFONTW::default();
            if GetObjectW(
                send(d.hwndItem, WM_GETFONT, 0, 0) as _,
                std::mem::size_of::<LOGFONTW>() as i32,
                (&mut info as *mut LOGFONTW).cast(),
            ) != 0
            {
                info.lfHeight = info.lfHeight * available / bounds.right;
                scaled = CreateFontIndirectW(&info);
                if !scaled.is_null() {
                    SelectObject(d.hDC, scaled);
                }
            }
        }
        DrawTextW(
            d.hDC,
            title.as_ptr(),
            -1,
            &mut r,
            DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | reading,
        );
        if d.itemState & ODS_FOCUS != 0 {
            InflateRect(&mut r, -4, -4);
            DrawFocusRect(d.hDC, &r);
        }
        SelectObject(d.hDC, old);
        if !scaled.is_null() {
            DeleteObject(scaled);
        }
    }
}
enum Action {
    Resize,
    Scale,
    Close,
    Cmd(i32),
    Drop(Vec<PathBuf>),
    Menu,
    BeginDrag,
    EndDrag(POINT),
    Refresh,
}
thread_local! {static ACTIONS:RefCell<VecDeque<Action>>=const{RefCell::new(VecDeque::new())};}
fn queue(a: Action) {
    ACTIONS.with_borrow_mut(|q| {
        if matches!(a, Action::Refresh | Action::Resize)
            && matches!(q.back(), Some(Action::Refresh | Action::Resize))
        {
            if matches!(a, Action::Resize) {
                q.pop_back();
                q.push_back(a)
            }
            return;
        }
        q.push_back(a)
    })
}
unsafe extern "system" fn wnd(w: HWND, m: u32, wp: usize, lp: isize) -> isize {
    unsafe {
        match m {
            WM_CLOSE => queue(Action::Close),
            WM_DESTROY => PostQuitMessage(0),
            WM_SIZE => {
                if wp != SIZE_MINIMIZED as usize {
                    queue(Action::Resize)
                }
            }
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
                queue(Action::Scale);
            }
            WM_GETMINMAXINFO => {
                let min = &mut *(lp as *mut MINMAXINFO);
                min.ptMinTrackSize.x = size(w, 800);
                min.ptMinTrackSize.y = size(w, 560);
            }
            WM_COMMAND => {
                let id = (wp & 65535) as i32;
                let code = (wp >> 16) as u32;
                if code == BN_CLICKED || code == CBN_SELCHANGE {
                    queue(Action::Cmd(id))
                }
            }
            WM_NOTIFY => {
                let h = &*(lp as *const NMHDR);
                if h.idFrom == LIST as usize {
                    match h.code {
                        NM_CUSTOMDRAW => {
                            let draw = &mut *(lp as *mut NMLVCUSTOMDRAW);
                            let stage = draw.nmcd.dwDrawStage;
                            if stage == CDDS_PREPAINT {
                                return CDRF_NOTIFYITEMDRAW as isize;
                            }
                            if stage == CDDS_ITEMPREPAINT {
                                return CDRF_NOTIFYSUBITEMDRAW as isize;
                            }
                            if stage == (CDDS_ITEMPREPAINT | CDDS_SUBITEM) && draw.iSubItem == 2 {
                                draw.clrText = match draw.nmcd.lItemlParam {
                                    1 => 0x3c7023,
                                    2 => COPPER,
                                    _ => INK,
                                };
                            }
                            return CDRF_DODEFAULT as isize;
                        }
                        NM_DBLCLK => queue(Action::Cmd(OPEN)),
                        NM_RCLICK => queue(Action::Menu),
                        LVN_BEGINDRAG => queue(Action::BeginDrag),
                        LVN_ITEMCHANGED => queue(Action::Refresh),
                        _ => {}
                    }
                }
            }
            WM_LBUTTONUP if GetCapture() == w => {
                ReleaseCapture();
                let mut p = POINT::default();
                GetCursorPos(&mut p);
                ScreenToClient(ctl(w, LIST), &mut p);
                queue(Action::EndDrag(p));
            }
            WM_DROPFILES => {
                let drop = wp as HDROP;
                let n = DragQueryFileW(drop, u32::MAX, null_mut(), 0);
                let mut files = vec![];
                for i in 0..n {
                    let len = DragQueryFileW(drop, i, null_mut(), 0);
                    let mut buf = vec![0u16; len as usize + 1];
                    DragQueryFileW(drop, i, buf.as_mut_ptr(), len + 1);
                    files.push(PathBuf::from(String::from_utf16_lossy(
                        &buf[..len as usize],
                    )));
                }
                DragFinish(drop);
                queue(Action::Drop(files));
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
                let id = GetDlgCtrlID(lp as HWND);
                let dc = wp as HDC;
                let bg = if matches!(id, EMPTY | GUIDE | PANE) {
                    0xffffff
                } else {
                    BACK
                };
                SetBkColor(dc, bg);
                SetDCBrushColor(dc, bg);
                SetTextColor(
                    dc,
                    if matches!(id, GUIDE | COUNT | HINT | SUB) {
                        MUTED
                    } else {
                        INK
                    },
                );
                return GetStockObject(DC_BRUSH) as _;
            }
            WM_DRAWITEM if wp != 0 => {
                paint_button(&*(lp as *const DRAWITEMSTRUCT));
                return 1;
            }
            WM_ERASEBKGND => {
                SetDCBrushColor(wp as _, BACK);
                FillRect(wp as _, &client(w), GetStockObject(DC_BRUSH));
                return 1;
            }
            _ => return DefWindowProcW(w, m, wp, lp),
        };
        0
    }
}
fn ctrl(w: HWND, id: i32, class: &str, style: u32) -> Result<HWND> {
    let h = unsafe {
        CreateWindowExW(
            0,
            wide(class).as_ptr(),
            null(),
            style | WS_CHILD | WS_CLIPSIBLINGS,
            0,
            0,
            1,
            1,
            w,
            id as _,
            GetModuleHandleW(null()),
            null(),
        )
    };
    ensure!(!h.is_null(), "Cannot create control {id}");
    Ok(h)
}
fn create(w: HWND) -> Result<()> {
    for &(id, _) in BTN {
        ctrl(w, id, "Button", WS_TABSTOP | BS_OWNERDRAW as u32)?;
    }
    for &(id, _) in CHECKS {
        ctrl(w, id, "Button", WS_TABSTOP | BS_AUTOCHECKBOX as u32)?;
    }
    for id in [PAGE, PICTURE, MARGIN, QUALITY_BOX, DEST, LANG] {
        ctrl(
            w,
            id,
            "ComboBox",
            WS_TABSTOP | CBS_DROPDOWNLIST as u32 | WS_VSCROLL,
        )?;
    }
    combo(
        ctl(w, LANG),
        &i18n::LANGUAGES
            .iter()
            .map(|l| l.name.to_owned())
            .collect::<Vec<_>>(),
        0,
    );
    ctrl(
        w,
        NAME,
        "Edit",
        WS_TABSTOP | WS_BORDER | ES_AUTOHSCROLL as u32,
    )?;
    send(ctl(w, NAME), EM_SETLIMITTEXT, 160, 0);
    let list = ctrl(
        w,
        LIST,
        "SysListView32",
        WS_TABSTOP | WS_BORDER | LVS_REPORT | LVS_SHOWSELALWAYS | LVS_NOCOLUMNHEADER,
    )?;
    send(
        list,
        LVM_SETEXTENDEDLISTVIEWSTYLE,
        0,
        (LVS_EX_DOUBLEBUFFER | LVS_EX_FULLROWSELECT | LVS_EX_INFOTIP | LVS_EX_LABELTIP) as _,
    );
    unsafe {
        SetWindowTheme(list, wide("Explorer").as_ptr(), null());
    }
    for i in 0..3 {
        let c = LVCOLUMNW {
            mask: LVCF_WIDTH,
            cx: 120,
            ..Default::default()
        };
        send(list, LVM_INSERTCOLUMNW, i, &c as *const _ as _);
    }
    ctrl(w, PROGRESS, "msctls_progress32", PBS_SMOOTH)?;
    for &(id, _) in STATIC {
        let flags = if id == EMPTY || id == GUIDE {
            SS_CENTER
        } else if matches!(id, NOTE | HINT) {
            SS_LEFT
        } else {
            SS_LEFT | SS_ENDELLIPSIS
        };
        ctrl(w, id, "Static", flags | SS_NOPREFIX)?;
    }
    let icon = ctrl(w, ICON, "Static", SS_ICON as _)?;
    send(
        icon,
        STM_SETICON,
        unsafe { LoadIconW(GetModuleHandleW(null()), 1 as _) } as usize,
        0,
    );
    Ok(())
}

const SS_CENTER: u32 = 1;
const SS_ICON: u32 = 3;
const SS_LEFT: u32 = 0;
const SS_ENDELLIPSIS: u32 = 0x4000;
const SS_NOPREFIX: u32 = 0x80;
enum Update {
    Scan(Scan, Vec<PathBuf>),
    Status(usize, State),
    Ask(usize, usize, Sender<bool>),
    Finish(Batch),
    Error(String),
}
struct Entry {
    path: PathBuf,
    state: State,
}
struct App {
    w: HWND,
    list: HWND,
    opts: Options,
    files: Vec<Entry>,
    skipped_pdfs: Vec<PathBuf>,
    fonts: Vec<HFONT>,
    tx: Sender<Update>,
    rx: Receiver<Update>,
    cancel: Option<Arc<AtomicBool>>,
    closing: bool,
    jobs: Vec<usize>,
    completed: usize,
    last: Option<PathBuf>,
    issues: Vec<String>,
}
impl App {
    fn c(&self, id: i32) -> HWND {
        ctl(self.w, id)
    }
    fn t(&self, s: &str) -> String {
        tr(&self.opts.language, s)
    }
    fn say(&self, s: &str) {
        set(self.c(NOTE), s)
    }
    fn busy(&self) -> bool {
        self.cancel.is_some()
    }
    fn dialog(&self, message: &str, flag: u32) -> i32 {
        unsafe {
            MessageBoxW(
                self.w,
                wide(message).as_ptr(),
                wide(APP_NAME).as_ptr(),
                flag,
            )
        }
    }
    fn refresh_fonts(&mut self) {
        unsafe {
            let fonts: Vec<_> = [(14, 400), (15, 600), (21, 600), (13, 400)]
                .into_iter()
                .map(|(h, b)| {
                    CreateFontW(
                        -size(self.w, h),
                        0,
                        0,
                        0,
                        b,
                        0,
                        0,
                        0,
                        1,
                        0,
                        0,
                        5,
                        0,
                        wide("Segoe UI").as_ptr(),
                    )
                })
                .collect();
            for id in LIST..=EXPORT_PDF {
                let h = self.c(id);
                if !h.is_null() {
                    let n = match id {
                        TITLE | EMPTY => 2,
                        GO | OUTPUT | OPT | ADD => 1,
                        COUNT | SUB | GUIDE | HINT => 3,
                        _ => 0,
                    };
                    send(h, WM_SETFONT, fonts[n] as usize, 1);
                }
            }
            for old in self.fonts.drain(..) {
                DeleteObject(old);
            }
            self.fonts = fonts;
        }
    }
    fn translate(&self) {
        set(self.w, APP_NAME);
        for &(id, t) in BTN.iter().chain(CHECKS).chain(STATIC) {
            // Keep paths and the product name in their original direction.
            if id != TITLE {
                unsafe {
                    let control = self.c(id);
                    let style = GetWindowLongPtrW(control, GWL_EXSTYLE);
                    let rtl = WS_EX_RTLREADING as isize;
                    let new_style = if self.opts.language.eq_ignore_ascii_case("ar") {
                        style | rtl
                    } else {
                        style & !rtl
                    };
                    if style != new_style {
                        SetWindowLongPtrW(control, GWL_EXSTYLE, new_style);
                    }
                }
            }
            if !t.is_empty() {
                set(self.c(id), &self.t(t))
            }
        }
        set(self.c(SUB), &self.t("Drop files. Get PDFs."));
        for (i, s) in ["Name", "Type", "Status"].iter().enumerate() {
            let mut title = wide(&self.t(s));
            let column = LVCOLUMNW {
                mask: LVCF_TEXT,
                pszText: title.as_mut_ptr(),
                ..Default::default()
            };
            send(self.list, LVM_SETCOLUMNW, i, &column as *const _ as _);
        }
        let o = &self.opts;
        for (id, options, current) in [
            (
                PAGE,
                &PAPERS[..],
                PAPERS.iter().position(|&x| x == o.page_size).unwrap_or(0),
            ),
            (
                PICTURE,
                &["Fit on the page", "Page matches picture"][..],
                usize::from(o.picture_page == "image"),
            ),
            (
                MARGIN,
                &["None", "Small (5 mm)", "Normal (15 mm)"][..],
                if o.picture_margin_mm >= 15. {
                    2
                } else {
                    usize::from(o.picture_margin_mm > 0.)
                },
            ),
            (
                QUALITY_BOX,
                &["High (recommended)", "Maximum", "Small file"][..],
                QUALITY.iter().position(|&x| x == o.quality).unwrap_or(0),
            ),
        ] {
            combo(
                self.c(id),
                &options.iter().map(|s| self.t(s)).collect::<Vec<_>>(),
                current,
            );
            send(self.c(id), CB_SETDROPPEDWIDTH, size(self.w, 320) as _, 0);
        }
        self.dest();
        for (id, val) in [(COMBINE, o.combine), (OPEN_AFTER, o.open_after)] {
            chk(self.c(id), val)
        }
        send(
            self.c(LANG),
            CB_SETCURSEL,
            i18n::find(&o.language).unwrap_or(0),
            0,
        );
        send(
            self.c(NAME),
            EM_SETCUEBANNER,
            1,
            wide(&self.t("Combined")).as_ptr() as _,
        );
        self.rebuild();
        self.layout();
    }
    fn dest(&self) {
        let s = if self.opts.folder.is_empty() {
            self.t("Choose a folder…")
        } else {
            self.opts.folder.clone()
        };
        combo(
            self.c(DEST),
            &[self.t("Next to the original files"), s],
            usize::from(!self.opts.folder.is_empty()),
        );
        send(self.c(DEST), CB_SETDROPPEDWIDTH, size(self.w, 480) as _, 0);
    }
    fn save(&self) -> bool {
        settings::save(&self.opts)
    }
    fn layout(&self) {
        let w = self.w;
        let r = client(w);
        let unit = |n| size(w, n);
        let (width, height) = (r.right * 96 / dpi(w), r.bottom * 96 / dpi(w));
        let margin = 18;
        let left = margin;
        let side = 302;
        let x = width - side - margin;
        let lw = x - 2 * margin;
        let place = |id, x, y, a, b| pos(self.c(id), unit(x), unit(y), unit(a), unit(b));
        place(ICON, 18, 17, 34, 34);
        let tools = if width < 900 { 235 } else { 330 };
        let header = (width - tools - 309).clamp(180, 300);
        place(TITLE, 62, 9, width - tools - header - 68, 28);
        place(SUB, 63, 36, width - tools - header - 68, 22);
        let action_x = width - tools - header;
        place(READ_PDF, action_x, 15, (header - 6) / 2, 34);
        place(
            EXPORT_PDF,
            action_x + (header - 6) / 2 + 6,
            15,
            (header - 6) / 2,
            34,
        );
        let short = width < 900;
        show(self.c(LANG_LABEL), !short);
        if !short {
            place(LANG_LABEL, width - 310, 20, 92, 26);
        }
        place(LANG, width - 219, 19, 201, 480);
        let add_width = 156.min((lw - 246) / 2);
        place(ADD, left, 66, add_width, 33);
        place(DIR, left + add_width + 5, 66, add_width, 33);
        place(UP, left + lw - 234, 66, 34, 33);
        place(DOWN, left + lw - 195, 66, 34, 33);
        place(REMOVE, left + lw - 156, 66, 80, 33);
        place(CLEAR, left + lw - 71, 66, 71, 33);
        let y0 = 110;
        let area = height - y0 - 105;
        let empty = self.files.is_empty();
        for id in [EMPTY, GUIDE, PANE] {
            show(self.c(id), empty)
        }
        show(self.list, !empty);
        for id in HEAD..=146 {
            show(self.c(id), !empty);
        }
        if empty {
            place(PANE, left, y0, lw, area);
            place(EMPTY, left + 8, y0 + area / 2 - 36, lw - 16, 37);
            place(GUIDE, left + 36, y0 + area / 2 + 5, lw - 72, 55);
        } else {
            place(HEAD, left + 3, y0, lw * 44 / 100 - 3, 21);
            place(145, left + lw * 44 / 100 + 3, y0, lw * 19 / 100 - 3, 21);
            place(146, left + lw * 63 / 100 + 3, y0, lw * 37 / 100 - 3, 21);
            place(LIST, left, y0 + 22, lw, area - 22);
            let tb = client(self.list).right;
            for (i, n) in [(0, tb * 44 / 100), (1, tb * 19 / 100), (2, tb * 37 / 100)] {
                send(self.list, LVM_SETCOLUMNWIDTH, i, n as _);
            }
        }
        place(COUNT, left, height - 97, lw, 22);
        let y = height - 58;
        let narrow = lw < 552;
        set(
            self.c(CLEAN),
            &self.t(if narrow {
                "Clear done"
            } else {
                "Remove completed"
            }),
        );
        set(
            self.c(RETRY),
            &self.t(if narrow { "Retry" } else { "Retry failed" }),
        );
        set(
            self.c(FOLDER),
            &self.t(if narrow { "Folder" } else { "Show in folder" }),
        );
        let mut offset = left;
        for (id, weight) in if narrow {
            [(RETRY, 19), (CLEAN, 33), (OPEN, 22), (FOLDER, 26)]
        } else {
            [(RETRY, 24), (CLEAN, 31), (OPEN, 18), (FOLDER, 27)]
        } {
            let a = (lw - 15) * weight / 100;
            place(id, offset, y, a, 36);
            offset += a + 5;
        }
        let o = &self.opts;
        let compact = height < 610;
        let dy = if compact { 29 } else { 37 };
        let mut y = 67;
        place(OUTPUT, x, y, side, 23);
        y += 25;
        place(DEST, x, y, side - 40, 165);
        place(PICK, x + side - 35, y - 1, 35, 26);
        y += 30;
        place(COMBINE, x, y, side, 22);
        y += 25;
        show(self.c(NAME), o.combine);
        if o.combine {
            place(NAME, x, y, side, 25);
            y += 30;
        }
        place(OPEN_AFTER, x, y, side, 22);
        y += 25;
        let has_folder = !self.skipped_pdfs.is_empty() && !o.combine;
        show(self.c(INCLUDE), has_folder);
        if has_folder {
            place(INCLUDE, x, y, side, 22);
            y += 25;
        }
        let has = |types: &[&str]| self.files.iter().any(|f| types.contains(&kind(&f.path)));
        let pic = has(&["Picture"]);
        let sheet = has(&["Spreadsheet"]);
        let office = sheet || has(&["Word document", "Presentation", "Drawing"]);
        let paper = pic || has(&["Text", "Markdown", "Table", "Email", "E-book"]);
        let quality = pic || office;
        let any = paper || quality;
        show(self.c(OPT), any);
        if any {
            y += 6;
            place(OPT, x, y, side, 22);
            y += 26;
        }
        let visible = [paper, pic, pic, quality];
        for (i, id) in MAP.into_iter().enumerate() {
            let label = LABEL1 + i as i32;
            show(self.c(id), visible[i]);
            show(self.c(label), visible[i]);
            if visible[i] {
                place(label, x, y + 3, 82, 22);
                place(id, x + 84, y, side - 84, 180);
                y += dy;
            }
        }
        show(self.c(ADV), office);
        if office {
            place(ADV, x, y, side, 28);
            y += 34;
        }
        let hint = if office {
            "Office documents keep their page layout. Quality depends on the engine."
        } else if pic {
            "Small file targets 150 dpi. Maximum keeps more detail."
        } else if !any {
            "Options appear when you add files."
        } else {
            "Text and tables use the selected paper size."
        };
        let hint_height = height - 162 - y;
        if hint_height >= 49 {
            set(self.c(HINT), &self.t(hint));
            place(HINT, x, y + 8, side, 45);
        } else {
            show(self.c(HINT), false)
        }
        let top = (height - 145).max(y + 1);
        place(NOTE, x, top, side, height - 82 - top);
        show(self.c(PROGRESS), self.busy());
        if self.busy() {
            place(PROGRESS, x, height - 76, side, 7);
        }
        place(GO, x, height - 60, side, 42);
        self.buttons();
        unsafe {
            InvalidateRect(w, null(), 1);
        }
    }
    fn buttons(&self) {
        let busy = self.busy();
        let selected = selection(self.list);
        let has = !selected.is_empty();
        let n = self.files.len();
        for &id in INTERACTIVE {
            enable(self.c(id), !busy)
        }
        for (id, on) in [
            (REMOVE, has),
            (CLEAR, n > 0 || !self.skipped_pdfs.is_empty()),
            (UP, has && selected[0] > 0),
            (DOWN, has && selected.last().unwrap() + 1 < n),
            (
                RETRY,
                self.files
                    .iter()
                    .any(|i| matches!(i.state, State::Failed(_) | State::Cancelled)),
            ),
            (
                CLEAN,
                self.files
                    .iter()
                    .any(|i| matches!(i.state, State::Saved(_))),
            ),
            (OPEN, self.output().is_some()),
            (FOLDER, has || self.last.is_some()),
        ] {
            enable(self.c(id), !busy && on);
        }
        let stopping = self
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed));
        enable(self.c(GO), !stopping && (busy || n > 0));
        set(
            self.c(GO),
            &self.t(if stopping {
                "Stopping…"
            } else if busy {
                "Cancel"
            } else {
                "Convert to PDF"
            }),
        );
        let mut info = self
            .t("Files in the list: {n}")
            .replace("{n}", &n.to_string());
        if let Some(i) = selected.first().and_then(|&i| self.files.get(i)) {
            info = if let State::Failed(ref e) = i.state {
                self.t(e)
            } else {
                i.path.display().to_string()
            };
        }
        set(self.c(COUNT), &info);
    }
    fn output(&self) -> Option<&Path> {
        let picked = selection(self.list);
        if let Some(i) = picked.first().and_then(|&i| self.files.get(i)) {
            if let State::Saved(p) = &i.state {
                return Some(p);
            }
            return None;
        }
        self.last.as_deref()
    }
    fn line(&self, i: usize, insert: bool) {
        let entry = &self.files[i];
        let p = &entry.path;
        if insert {
            row(
                self.list,
                i,
                0,
                &p.file_name().unwrap_or_default().to_string_lossy(),
                true,
            );
        }
        row(self.list, i, 1, &self.t(kind(p)), false);
        let msg = if let State::Saved(p) = &entry.state {
            self.t("Saved as {name}").replace(
                "{name}",
                &p.file_name().unwrap_or_default().to_string_lossy(),
            )
        } else {
            self.t(entry.state.label())
        };
        row(self.list, i, 2, &msg, false);
        let status = LVITEMW {
            mask: LVIF_PARAM,
            iItem: i as _,
            lParam: match entry.state {
                State::Saved(_) => 1,
                State::Failed(_) => 2,
                _ => 0,
            },
            ..Default::default()
        };
        send(self.list, LVM_SETITEMW, 0, &status as *const _ as _);
    }
    fn rebuild(&self) {
        send(self.list, WM_SETREDRAW, 0, 0);
        send(self.list, LVM_DELETEALLITEMS, 0, 0);
        for i in 0..self.files.len() {
            self.line(i, true);
        }
        send(self.list, WM_SETREDRAW, 1, 0);
        unsafe {
            InvalidateRect(self.list, null(), 1);
        }
    }
    fn reorder(&mut self, to: Option<usize>, step: i32) {
        let indices = selection(self.list);
        if indices.is_empty() {
            return;
        }
        let mut selected: HashSet<usize> = indices.iter().copied().collect();
        if let Some(to) = to {
            let dest = to
                .saturating_sub(indices.iter().filter(|&&i| i < to).count())
                .min(self.files.len() - indices.len());
            let mut picked = Vec::new();
            for &i in indices.iter().rev() {
                picked.push(self.files.remove(i));
            }
            self.files.splice(dest..dest, picked.into_iter().rev());
            selected = (dest..dest + indices.len()).collect();
        } else {
            if (step < 0 && indices[0] == 0)
                || (step > 0 && indices.last() == Some(&(self.files.len() - 1)))
            {
                return;
            }
            let mut order = indices;
            if step > 0 {
                order.reverse()
            }
            selected.clear();
            for i in order {
                let j = (i as i32 + step) as usize;
                self.files.swap(i, j);
                selected.insert(j);
            }
        }
        self.rebuild();
        for i in selected {
            select(self.list, i as _, true);
            send(self.list, LVM_ENSUREVISIBLE, i, 0);
        }
    }

    fn begin(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() || self.busy() {
            return;
        }
        self.jobs.clear();
        let tx = self.tx.clone();
        let stop = Arc::new(AtomicBool::new(false));
        self.cancel = Some(stop.clone());
        self.say(&self.t("Scanning files…"));
        self.layout();
        thread::spawn(move || {
            let explicit: HashSet<_> = paths
                .iter()
                .filter_map(|p| {
                    std::path::absolute(p)
                        .ok()
                        .map(|p| p.to_string_lossy().to_lowercase())
                })
                .collect();
            let mut found = scan(paths, true, &stop);
            let mut implicit = vec![];
            found.files.retain(|p| {
                if ext(p) == "pdf" && !explicit.contains(&p.to_string_lossy().to_lowercase()) {
                    implicit.push(p.clone());
                    false
                } else {
                    true
                }
            });
            let _ = tx.send(Update::Scan(found, implicit));
        });
    }
    fn add(&mut self, files: Vec<PathBuf>) {
        let mut seen: HashSet<_> = self
            .files
            .iter()
            .map(|e| e.path.to_string_lossy().to_lowercase())
            .collect();
        for p in files {
            if seen.insert(p.to_string_lossy().to_lowercase()) {
                self.files.push(Entry {
                    path: p,
                    state: State::Ready,
                })
            }
        }
    }
    fn implicit(&mut self) {
        if self.opts.combine || checked(self.c(INCLUDE)) {
            self.add(self.skipped_pdfs.clone())
        } else {
            let skipped: HashSet<_> = self.skipped_pdfs.iter().collect();
            self.files.retain(|e| !skipped.contains(&e.path));
        }
        self.rebuild();
        self.layout()
    }
    fn pick(&mut self) {
        if let Some(dir) = rfd::FileDialog::new()
            .set_title(self.t("Save PDFs in"))
            .pick_folder()
        {
            self.opts.folder = dir.display().to_string();
        }
        self.dest()
    }
    fn start_batch(&mut self, retry: bool) {
        if let Some(flag) = &self.cancel {
            flag.store(true, Ordering::Release);
            self.say(&self.t("Stopping…"));
            self.buttons();
            return;
        }
        if self.files.is_empty() {
            return;
        }
        if !self.issues.is_empty() {
            let msg = format!(
                "{}\n\n{}\n\n{}",
                self.t("Some files were skipped."),
                self.issues
                    .iter()
                    .take(4)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n"),
                self.t("Continue with the listed files?")
            );
            if self.dialog(&msg, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) != IDYES {
                return;
            }
            self.issues.clear();
        }
        let o = self.opts.clone();
        let pending = self
            .files
            .iter()
            .any(|e| !matches!(e.state, State::Saved(_)));
        self.jobs = (0..self.files.len())
            .filter(|&i| {
                o.combine
                    || if retry {
                        matches!(self.files[i].state, State::Failed(_) | State::Cancelled)
                    } else {
                        !pending || !matches!(self.files[i].state, State::Saved(_))
                    }
            })
            .collect();
        if self.jobs.is_empty() {
            return;
        }
        let mut name = clean_name(&text(self.c(NAME)));
        if name.is_empty() {
            name = self.t("Combined")
        }
        let files: Vec<_> = self
            .jobs
            .iter()
            .map(|&i| {
                self.files[i].state = State::Waiting;
                self.files[i].path.clone()
            })
            .collect();
        self.last = None;
        self.completed = 0;
        self.save();
        self.rebuild();
        send(
            self.c(PROGRESS),
            PBM_SETRANGE32,
            0,
            (files.len() + usize::from(o.combine)) as _,
        );
        send(self.c(PROGRESS), PBM_SETPOS, 0, 0);
        self.say(
            &self
                .t("Converting files: {n}")
                .replace("{n}", &files.len().to_string()),
        );
        let stop = Arc::new(AtomicBool::new(false));
        self.cancel = Some(stop.clone());
        self.layout();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let done = std::panic::catch_unwind(|| {
                engine::batch(
                    &files,
                    &o,
                    &name,
                    &stop,
                    |i, state| {
                        let _ = tx.send(Update::Status(i, state));
                    },
                    |saved, total| {
                        let (q, a) = mpsc::channel();
                        if tx.send(Update::Ask(saved, total, q)).is_err() {
                            return false;
                        }
                        a.recv().unwrap_or(false)
                    },
                    false,
                )
            });
            let _ = tx.send(match done {
                Ok(b) => Update::Finish(b),
                Err(_) => Update::Error("Conversion failed.".into()),
            });
        });
    }
    fn finish_note(&self) {
        let count =
            |filter: fn(&State) -> bool| self.files.iter().filter(|e| filter(&e.state)).count();
        let mut lines = vec![];
        for (n, label) in [
            (count(|s| matches!(s, State::Saved(_))), "Converted: {n}"),
            (count(|s| matches!(s, State::Failed(_))), "Failed: {n}"),
            (count(|s| matches!(s, State::Cancelled)), "Cancelled: {n}"),
        ] {
            if n > 0 {
                lines.push(self.t(label).replace("{n}", &n.to_string()))
            }
        }
        let mut note = lines.join("   ");
        if let Some(p) = &self.last {
            note.push('\n');
            note.push_str(&self.t("Saved as {name}").replace(
                "{name}",
                &p.file_name().unwrap_or_default().to_string_lossy(),
            ));
        }
        self.say(&note);
    }
    fn update(&mut self, event: Update) {
        match event {
            Update::Scan(scan, implicit) => {
                let cancelled = self
                    .cancel
                    .take()
                    .is_some_and(|f| f.load(Ordering::Relaxed));
                if !cancelled {
                    let mut skipped: HashSet<_> = self.skipped_pdfs.iter().cloned().collect();
                    let mut have: HashSet<_> = self.files.iter().map(|i| i.path.clone()).collect();
                    for p in implicit {
                        if have.insert(p.clone()) && skipped.insert(p.clone()) {
                            self.skipped_pdfs.push(p)
                        }
                    }
                    let explicit: HashSet<_> = scan.files.iter().collect();
                    self.skipped_pdfs.retain(|p| !explicit.contains(p));
                    self.add(scan.files);
                    self.issues.extend(scan.issues);
                    self.implicit();
                    self.say(&if !self.issues.is_empty() {
                        format!(
                            "{} {}",
                            self.t("Some files were skipped."),
                            self.issues.len()
                        )
                    } else if self.files.is_empty() {
                        self.t("No supported files found.")
                    } else {
                        String::new()
                    });
                } else {
                    self.say(&self.t("Cancelled"))
                }
                self.layout()
            }
            Update::Status(i, s) => {
                if let Some(&j) = self.jobs.get(i) {
                    if !matches!(s, State::Running) {
                        self.completed += 1;
                        send(self.c(PROGRESS), PBM_SETPOS, self.completed, 0);
                    }
                    self.files[j].state = s;
                    self.line(j, false);
                    self.say(&format!(
                        "{}   {} / {}",
                        self.t("Converting…"),
                        self.completed,
                        self.jobs.len()
                    ));
                } else {
                    self.say(&self.t("Combining PDFs…"))
                }
            }
            Update::Ask(n, total, answer) => {
                let message = self
                    .t("Only {n} of {total} files converted. Save a partial PDF?")
                    .replace("{n}", &n.to_string())
                    .replace("{total}", &total.to_string());
                let yes = !self.closing
                    && self.dialog(&message, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES;
                let _ = answer.send(yes);
            }
            Update::Finish(b) => {
                for (i, state) in self.jobs.iter().copied().zip(b.items) {
                    self.files[i].state = state;
                    self.line(i, false);
                }
                self.last = b.combined.or_else(|| {
                    self.jobs.iter().find_map(|&i| {
                        if let State::Saved(p) = &self.files[i].state {
                            Some(p.clone())
                        } else {
                            None
                        }
                    })
                });
                self.cancel = None;
                self.layout();
                self.finish_note();
                if let Some(e) = b.error {
                    self.say(&self.t(&e))
                }
                if self.opts.open_after
                    && !self.closing
                    && let Some(p) = &self.last
                {
                    reveal(p)
                }
                unsafe {
                    FlashWindow(self.w, 0);
                }
            }
            Update::Error(e) => {
                self.cancel = None;
                self.say(&self.t(&e));
                self.layout()
            }
        }
        if self.closing && !self.busy() {
            self.close()
        }
    }
    fn close(&mut self) {
        if self.busy() {
            if !self.closing
                && self.dialog(
                    &self.t("Files are still being converted. Stop and close?"),
                    MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2,
                ) == IDYES
            {
                self.closing = true;
                self.start_batch(false);
            }
        } else {
            self.save();
            unsafe {
                DestroyWindow(self.w);
            }
        }
    }
    fn menu(&mut self, advanced: bool) {
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return;
            }
            let add = |id: i32, name: &str, checked: bool| {
                AppendMenuW(
                    menu,
                    MF_STRING | if checked { MF_CHECKED } else { 0 },
                    id as _,
                    wide(&self.t(name)).as_ptr(),
                );
            };
            if advanced {
                for (i, label) in ["Automatic", "Microsoft Office", "LibreOffice"]
                    .iter()
                    .enumerate()
                {
                    add(201 + i as i32, label, self.opts.engine == ENGINES[i]);
                }
                AppendMenuW(menu, MF_SEPARATOR, 0, null());
                add(
                    204,
                    "Fit wide spreadsheets to page width",
                    self.opts.fit_sheets,
                );
            } else {
                if self.output().is_some() {
                    add(OPEN, "Open PDF", false);
                    add(FOLDER, "Show PDF in folder", false);
                }
                if self.selected().is_some_and(|p| ext(p) == "pdf") || self.output().is_some() {
                    add(READ_PDF, "Read PDF…", false);
                    add(EXPORT_PDF, "Export PDF…", false);
                }
                add(REVEAL, "Show original in folder", false);
                if self.selected().is_some_and(can_open) {
                    add(ORIGINAL, "Open original", false);
                }
                if !self.busy() {
                    add(REMOVE, "Remove from list", false);
                }
            }
            let mut p = POINT::default();
            GetCursorPos(&mut p);
            if advanced {
                let mut r = RECT::default();
                GetWindowRect(self.c(ADV), &mut r);
                p = POINT {
                    x: r.left,
                    y: r.bottom,
                };
            }
            let action = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                p.x,
                p.y,
                0,
                self.w,
                null(),
            );
            DestroyMenu(menu);
            if action != 0 {
                queue(Action::Cmd(action));
            }
        }
    }
    fn selected(&self) -> Option<&Path> {
        selection(self.list)
            .first()
            .and_then(|&i| self.files.get(i))
            .map(|e| e.path.as_path())
    }
    fn command(&mut self, id: i32) {
        if self.busy() && id != GO {
            return;
        }
        match id {
            READ_PDF | EXPORT_PDF => {
                let pdf = self
                    .selected()
                    .filter(|p| ext(p) == "pdf")
                    .map(Path::to_owned)
                    .or_else(|| {
                        self.selected()
                            .and_then(|_| self.output().map(Path::to_owned))
                    })
                    .or_else(|| reader::pick(&self.opts.language));
                if let Some(path) = pdf
                    && let Err(e) = reader::launch(&path, id == EXPORT_PDF)
                {
                    self.say(&format!("{}: {e}", self.t("Cannot open PDF")));
                }
            }
            GO | RETRY => self.start_batch(id == RETRY),
            ADD => {
                let extensions: Vec<_> = TYPES.keys().map(String::as_str).collect();
                let mut picker = rfd::FileDialog::new()
                    .set_title(self.t("Add files"))
                    .add_filter(self.t("All supported files"), &extensions);
                let groups: std::collections::BTreeSet<_> = TYPES.values().collect();
                for group in groups {
                    let suffixes: Vec<_> = TYPES
                        .iter()
                        .filter(|(_, t)| t == &group)
                        .map(|(k, _)| k.as_str())
                        .collect();
                    picker = picker.add_filter(self.t(group), &suffixes);
                }
                if let Some(paths) = picker.pick_files() {
                    self.begin(paths)
                }
            }
            DIR => {
                if let Some(path) = rfd::FileDialog::new()
                    .set_title(self.t("Add every supported file in a folder"))
                    .pick_folder()
                {
                    self.begin(vec![path])
                }
            }
            REMOVE | CLEAR | CLEAN => {
                let selected: HashSet<_> = selection(self.list).into_iter().collect();
                let mut remove = HashSet::new();
                for (i, e) in self.files.iter().enumerate() {
                    if id == CLEAR
                        || id == REMOVE && selected.contains(&i)
                        || id == CLEAN && matches!(e.state, State::Saved(_))
                    {
                        remove.insert(e.path.clone());
                    }
                }
                self.files.retain(|e| !remove.contains(&e.path));
                self.skipped_pdfs
                    .retain(|p| id != CLEAR && !remove.contains(p));
                if id == CLEAR {
                    self.issues.clear();
                    chk(self.c(INCLUDE), false);
                }
                self.last = None;
                self.say("");
                self.rebuild();
                self.layout()
            }
            UP | DOWN => self.reorder(None, if id == UP { -1 } else { 1 }),
            LANG => {
                if let Some(lang) = i18n::LANGUAGES.get(idx(self.c(LANG))) {
                    self.opts.language = lang.code.into();
                    self.translate();
                    self.finish_note();
                    if !self.save() {
                        self.say(&self.t("Could not save settings."));
                    }
                }
            }
            COMBINE | INCLUDE => {
                self.opts.combine = checked(self.c(COMBINE));
                self.implicit();
            }
            OPEN_AFTER => self.opts.open_after = checked(self.c(id)),
            DEST => {
                if idx(self.c(DEST)) == 0 {
                    self.opts.folder.clear();
                    self.dest()
                } else {
                    self.pick()
                }
            }
            PICK => self.pick(),
            PAGE => self.opts.page_size = PAPERS[idx(self.c(id))].into(),
            PICTURE => {
                self.opts.picture_page = if idx(self.c(id)) == 0 {
                    "page"
                } else {
                    "image"
                }
                .into()
            }
            MARGIN => self.opts.picture_margin_mm = [0., 5., 15.][idx(self.c(id))],
            QUALITY_BOX => self.opts.quality = QUALITY[idx(self.c(id))].into(),
            ADV => self.menu(true),
            201..=203 => self.opts.engine = ENGINES[(id - 201) as usize].into(),
            204 => self.opts.fit_sheets = !self.opts.fit_sheets,
            OPEN => {
                if let Some(p) = self.output().filter(|p| ext(p) == "pdf") {
                    open_file(p)
                } else if let Some(p) = self.selected() {
                    if ext(p) == "pdf" {
                        open_file(p)
                    } else {
                        reveal(p)
                    }
                }
            }
            ORIGINAL => {
                if let Some(p) = self.selected().filter(|p| can_open(p)) {
                    open_file(p)
                }
            }
            REVEAL => {
                if let Some(p) = self.selected() {
                    reveal(p)
                }
            }
            FOLDER => {
                if let Some(p) = self.output().or_else(|| self.selected()) {
                    reveal(p)
                }
            }
            _ => {}
        }
    }
}
fn can_open(p: &Path) -> bool {
    // Office, web, email and script sources must not bypass conversion by
    // launching their associated application from the queue.
    matches!(
        ext(p).as_str(),
        "pdf"
            | "jpg"
            | "jpeg"
            | "jfif"
            | "png"
            | "bmp"
            | "gif"
            | "webp"
            | "tif"
            | "tiff"
            | "heic"
            | "heif"
            | "avif"
    )
}
fn reveal(p: &Path) {
    let Ok(path) = guard::local_path(p) else {
        return;
    };
    // Pass a shell item, never a command line composed from a filename.
    unsafe {
        let item = ILCreateFromPathW(wide(&path.to_string_lossy()).as_ptr());
        if !item.is_null() {
            SHOpenFolderAndSelectItems(item, 0, null(), 0);
            ILFree(item);
        }
    }
}
fn open_file(p: &Path) {
    let Ok(path) = guard::local_path(p) else {
        return;
    };
    if path.is_file() && ext(&path) == "pdf" {
        let _ = reader::launch(&path, false);
        return;
    }
    if path.is_dir() || (path.is_file() && can_open(&path)) {
        unsafe {
            ShellExecuteW(
                null_mut(),
                wide("open").as_ptr(),
                wide(&path.to_string_lossy()).as_ptr(),
                null(),
                null(),
                SW_SHOWNORMAL,
            );
        }
    }
}
fn settings() -> Options {
    if let Some(opts) = settings::load() {
        return opts;
    }
    let mut opt = Options::default();
    let mut buf = [0u16; 8];
    unsafe {
        windows_sys::Win32::Globalization::GetLocaleInfoEx(null(), 0x100A, buf.as_mut_ptr(), 8);
    }
    opt.page_size = match buf[0] {
        49 => "Letter",
        53 => "Legal",
        _ => "A4",
    }
    .into();
    opt
}
pub fn start(args: Vec<String>) -> Result<()> {
    unsafe {
        let _ = windows_sys::Win32::System::Com::CoInitializeEx(null(), 2);
        InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as _,
            dwICC: ICC_STANDARD_CLASSES | ICC_PROGRESS_CLASS | ICC_LISTVIEW_CLASSES,
        });
        let inst = GetModuleHandleW(null());
        let name = wide("RustyPDFConverter");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd),
            hInstance: inst,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            hIcon: LoadIconW(inst, 1 as _),
            lpszClassName: name.as_ptr(),
            ..Default::default()
        };
        ensure!(
            RegisterClassW(&wc) != 0,
            "Cannot register Rusty PDF Converter"
        );
        let w = CreateWindowExW(
            WS_EX_ACCEPTFILES,
            name.as_ptr(),
            wide(APP_NAME).as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1000,
            680,
            null_mut(),
            null_mut(),
            inst,
            null(),
        );
        ensure!(!w.is_null(), "Cannot open Rusty PDF Converter");
        let mut area = RECT::default();
        SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut area as *mut _ as _, 0);
        let width = size(w, 1030).min(area.right - area.left);
        let height = size(w, 690).min(area.bottom - area.top);
        SetWindowPos(
            w,
            null_mut(),
            (area.right + area.left - width) / 2,
            (area.bottom + area.top - height) / 2,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        create(w)?;
        let (tx, rx) = mpsc::channel();
        let mut app = App {
            w,
            list: ctl(w, LIST),
            opts: settings(),
            files: vec![],
            skipped_pdfs: vec![],
            fonts: vec![],
            tx,
            rx,
            cancel: None,
            closing: false,
            jobs: vec![],
            completed: 0,
            last: None,
            issues: vec![],
        };
        app.refresh_fonts();
        app.translate();
        ShowWindow(w, SW_SHOWDEFAULT);
        UpdateWindow(w);
        app.begin(args.into_iter().map(PathBuf::from).collect());
        let mut msg = MSG::default();
        let mut polling = false;
        loop {
            while let Some(a) = ACTIONS.with_borrow_mut(|q| q.pop_front()) {
                if IsWindow(w) == 0 {
                    break;
                }
                match a {
                    Action::Resize => app.layout(),
                    Action::Refresh => app.buttons(),
                    Action::Scale => {
                        app.refresh_fonts();
                        app.layout()
                    }
                    Action::Close => app.close(),
                    Action::Cmd(id) => app.command(id),
                    Action::Menu => app.menu(false),
                    Action::Drop(paths) => app.begin(paths),
                    Action::BeginDrag if !app.busy() => {
                        SetCapture(w);
                    }
                    Action::EndDrag(p) if !app.busy() => {
                        let mut hit = LVHITTESTINFO {
                            pt: p,
                            ..Default::default()
                        };
                        let index = send(app.list, LVM_HITTEST, 0, &mut hit as *mut _ as _);
                        let r = client(app.list);
                        if PtInRect(&r, p) != 0 {
                            app.reorder(
                                Some(if index < 0 {
                                    app.files.len()
                                } else {
                                    index as _
                                }),
                                0,
                            );
                        }
                    }
                    _ => {}
                }
            }
            for _ in 0..200 {
                if let Ok(event) = app.rx.try_recv() {
                    app.update(event)
                } else {
                    break;
                }
            }
            if IsWindow(w) == 0 {
                break;
            }
            if polling != app.busy() {
                polling = app.busy();
                if polling {
                    SetTimer(w, 1, 35, None);
                } else {
                    KillTimer(w, 1);
                }
            }
            if GetMessageW(&mut msg, null_mut(), 0, 0) <= 0 {
                break;
            }
            if msg.message == WM_KEYDOWN {
                let ctrl = GetKeyState(VK_CONTROL as i32) < 0;
                let action = match msg.wParam as u16 {
                    79 if ctrl => ADD,
                    VK_RETURN if ctrl => GO,
                    VK_DELETE if GetFocus() == app.list => REMOVE,
                    VK_RETURN if GetFocus() == app.list => OPEN,
                    65 if ctrl && GetFocus() == app.list => {
                        select(app.list, -1, true);
                        continue;
                    }
                    VK_ESCAPE if app.busy() => GO,
                    _ => 0,
                };
                if action != 0 {
                    queue(Action::Cmd(action));
                    continue;
                }
            }
            if IsDialogMessageW(w, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        for font in app.fonts {
            DeleteObject(font);
        }
        windows_sys::Win32::System::Com::CoUninitialize();
    }
    Ok(())
}
