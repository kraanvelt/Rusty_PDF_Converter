//! Late-bound Office automation. Each call runs in a short-lived STA worker so
//! a modal dialog or a stalled COM server cannot block the converter's UI.
use super::lifecycle;
use anyhow::{Context, Result, bail, ensure};
use std::{mem::ManuallyDrop, path::Path};
use windows::{
    Win32::{
        Foundation::{DISP_E_PARAMNOTFOUND, HWND},
        System::{
            Com::{
                CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize, DISPATCH_FLAGS, DISPATCH_METHOD, DISPATCH_PROPERTYGET,
                DISPATCH_PROPERTYPUT, DISPPARAMS, EXCEPINFO, IDispatch,
            },
            Ole::DISPID_PROPERTYPUT,
            Variant::{
                VARIANT as V, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_BSTR, VT_ERROR,
            },
        },
    },
    core::{GUID, HSTRING, PCWSTR},
};

const FORCE_DISABLE: i32 = 3;
const NO_PASSWORD: &str = "\x01no-password";

fn missing() -> V {
    V {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_ERROR,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: VARIANT_0_0_0 {
                    scode: DISP_E_PARAMNOTFOUND.0,
                },
            }),
        },
    }
}

struct Dispatch(IDispatch);

impl Dispatch {
    fn invoke(&self, name: &str, flags: DISPATCH_FLAGS, mut args: Vec<V>) -> Result<V> {
        let method = HSTRING::from(name);
        let mut id = 0;
        let mut value = V::default();
        let mut error = EXCEPINFO::default();
        let mut named = DISPID_PROPERTYPUT;
        args.reverse(); // IDispatch expects right-to-left arguments.
        let put = flags == DISPATCH_PROPERTYPUT;
        let params = DISPPARAMS {
            cArgs: args.len() as _,
            rgvarg: args.as_mut_ptr(),
            cNamedArgs: u32::from(put),
            rgdispidNamedArgs: if put {
                &mut named
            } else {
                std::ptr::null_mut()
            },
        };
        // All referenced buffers remain alive through Invoke. VARIANTs own their
        // BSTR/IDispatch references. The three EXCEPINFO strings need explicit cleanup.
        unsafe {
            self.0
                .GetIDsOfNames(
                    &GUID::zeroed(),
                    &PCWSTR(method.as_ptr()),
                    1,
                    0x0409,
                    &mut id,
                )
                .with_context(|| format!("Unknown Office member {name}"))?;
            let result = self.0.Invoke(
                id,
                &GUID::zeroed(),
                0x0409,
                flags,
                &params,
                if put { None } else { Some(&mut value) },
                Some(&mut error),
                None,
            );
            let detail = String::from_utf16_lossy(&error.bstrDescription);
            ManuallyDrop::drop(&mut error.bstrSource);
            ManuallyDrop::drop(&mut error.bstrDescription);
            ManuallyDrop::drop(&mut error.bstrHelpFile);
            result.with_context(|| format!("Office {name}: {detail}"))?;
        }
        Ok(value)
    }
    fn get(&self, name: &str) -> Result<V> {
        self.invoke(name, DISPATCH_PROPERTYGET, vec![])
    }
    fn set(&self, name: &str, v: impl Into<V>) -> Result<()> {
        self.invoke(name, DISPATCH_PROPERTYPUT, vec![v.into()])?;
        Ok(())
    }
    fn call(&self, name: &str, args: Vec<V>) -> Result<V> {
        self.invoke(name, DISPATCH_METHOD, args)
    }
    fn object(&self, name: &str) -> Result<Self> {
        Ok(Self(IDispatch::try_from(&self.get(name)?)?))
    }
    fn at(&self, name: &str, args: Vec<V>) -> Result<Self> {
        let value = self.invoke(name, DISPATCH_PROPERTYGET | DISPATCH_METHOD, args)?;
        Ok(Self(IDispatch::try_from(&value)?))
    }
    fn int(&self, name: &str) -> Result<i32> {
        Ok(i32::try_from(&self.get(name)?)?)
    }
    fn number(&self, name: &str) -> Result<f64> {
        Ok(f64::try_from(&self.get(name)?)?)
    }
    fn visible(&self) -> Result<bool> {
        Ok(bool::try_from(&self.get("Visible")?)?)
    }
}

fn word(app: &Dispatch, src: &str, out: &str, small: bool) -> Result<()> {
    app.set("Visible", false)?;
    app.set("DisplayAlerts", 0)?;
    app.set("AutomationSecurity", FORCE_DISABLE)?;
    ensure!(
        app.int("AutomationSecurity")? == FORCE_DISABLE,
        "Cannot disable Office macros."
    );
    let doc = app.object("Documents")?.at(
        "Open",
        vec![
            src.into(),
            false.into(),
            true.into(),
            false.into(),
            NO_PASSWORD.into(),
            missing(),
            missing(),
            missing(),
            missing(),
            missing(),
            missing(),
            false.into(),
            missing(),
            missing(),
            true.into(),
        ],
    )?;
    let saved = doc.call(
        "ExportAsFixedFormat",
        vec![
            out.into(),
            17.into(),
            false.into(),
            i32::from(small).into(),
            0.into(),
            1.into(),
            1.into(),
            0.into(),
            true.into(),
            true.into(),
            1.into(),
            true.into(),
        ],
    );
    let _ = doc.call("Close", vec![0.into()]);
    saved?;
    Ok(())
}

fn occupied(sheet: &Dispatch) -> Result<(i32, i32)> {
    let mut row = 1;
    let mut col = 1;
    let cells = sheet.object("Cells")?;
    let first = sheet.at("Range", vec!["A1".into()])?;
    // Search backward by rows, then columns. UsedRange includes purely formatted cells.
    for order in [1, 2] {
        let hit = cells.call(
            "Find",
            vec![
                "*".into(),
                first.0.clone().into(),
                (-4123).into(),
                2.into(),
                order.into(),
                2.into(),
            ],
        )?;
        if let Ok(found) = IDispatch::try_from(&hit) {
            let found = Dispatch(found);
            row = row.max(found.int("Row")?);
            col = col.max(found.int("Column")?);
        }
    }
    let shapes = sheet.object("Shapes")?;
    for n in 1..=shapes.int("Count")? {
        let at = shapes
            .at("Item", vec![n.into()])?
            .object("BottomRightCell")?;
        row = row.max(at.int("Row")?);
        col = col.max(at.int("Column")?);
    }
    Ok((row, col))
}

fn fit_sheet(sheet: &Dispatch) -> Result<()> {
    let setup = sheet.object("PageSetup")?;
    let (row, col) = occupied(sheet)?;
    let used = sheet.object("UsedRange")?;
    if used.int("Column")? + used.object("Columns")?.int("Count")? - col > 50
        || used.int("Row")? + used.object("Rows")?.int("Count")? - row > 1000
    {
        let area = setup.get("PrintArea")?;
        // A non-empty print area is an explicit choice by the workbook author.
        if area.is_empty()
            || (area.vt() == VT_BSTR
                && unsafe { area.Anonymous.Anonymous.Anonymous.bstrVal.is_empty() })
        {
            let top = sheet.at("Cells", vec![1.into(), 1.into()])?;
            let end = sheet.at("Cells", vec![row.into(), col.into()])?;
            let span = sheet.at("Range", vec![top.0.into(), end.0.into()])?;
            setup.set("PrintArea", span.get("Address")?)?;
        }
    }
    let zoom = setup.get("Zoom")?;
    if zoom.vt() == VT_BOOL && !bool::try_from(&zoom)? {
        return Ok(());
    }
    let usable = if setup.int("Orientation")? == 2 {
        842.0
    } else {
        595.0
    } - setup.number("LeftMargin")?
        - setup.number("RightMargin")?;
    let last = sheet.at("Cells", vec![1.into(), col.into()])?;
    let width = last.number("Left")? + last.number("Width")?;
    if width * f64::try_from(&zoom)? / 100.0 > usable {
        if width > usable * 1.25 {
            setup.set("Orientation", 2)?;
        }
        setup.set("Zoom", false)?;
        setup.set("FitToPagesWide", 1)?;
        setup.set("FitToPagesTall", false)?;
    }
    Ok(())
}

fn excel(app: &Dispatch, src: &str, out: &str, fit: bool, small: bool) -> Result<()> {
    app.set("Visible", false)?;
    app.set("DisplayAlerts", false)?;
    app.set("EnableEvents", false)?;
    // Open below passes UpdateLinks = 0 explicitly. Suppressing AskToUpdateLinks
    // would instead tell Excel to update links without prompting.
    app.set("AutomationSecurity", FORCE_DISABLE)?;
    ensure!(
        app.int("AutomationSecurity")? == FORCE_DISABLE,
        "Cannot disable Office macros."
    );
    let book = app.object("Workbooks")?.at(
        "Open",
        vec![
            src.into(),
            0.into(),
            true.into(),
            missing(),
            NO_PASSWORD.into(),
            missing(),
            true.into(),
            missing(),
            missing(),
            missing(),
            false.into(),
            missing(),
            false.into(),
        ],
    )?;
    let export = (|| -> Result<()> {
        if fit {
            let sheets = book.object("Worksheets")?;
            for n in 1..=sheets.int("Count")? {
                let sheet = sheets.at("Item", vec![n.into()])?;
                // Protected sheets and PCs without a printer can disallow changes.
                let _ = fit_sheet(&sheet);
            }
        }
        book.call(
            "ExportAsFixedFormat",
            vec![
                0.into(),
                out.into(),
                i32::from(small).into(),
                true.into(),
                false.into(),
            ],
        )?;
        Ok(())
    })();
    let _ = book.call("Close", vec![false.into()]);
    export
}

fn powerpoint(app: &Dispatch, src: &str, out: &str) -> Result<()> {
    let prior = app.get("AutomationSecurity")?;
    app.set("AutomationSecurity", FORCE_DISABLE)?;
    ensure!(
        app.int("AutomationSecurity")? == FORCE_DISABLE,
        "Cannot disable Office macros."
    );
    // Restore security immediately after Open, including when import fails.
    let opened = app
        .object("Presentations")
        .and_then(|decks| decks.at("Open", vec![src.into(), (-1).into(), 0.into(), 0.into()]));
    let _ = app.set("AutomationSecurity", prior);
    let deck = opened?;
    let saved = deck.call("SaveAs", vec![out.into(), 32.into()]);
    let _ = deck.call("Close", vec![]);
    saved?;
    Ok(())
}

fn automate(kind: &str, src: &str, out: &str, dir: &Path, fit: bool, small: bool) -> Result<()> {
    let class = super::office_class(kind).context(super::MISSING_MS)?;
    let app: IDispatch = unsafe { CoCreateInstance(&class, None, CLSCTX_LOCAL_SERVER)? };
    let app = Dispatch(app);
    // A COM activation may return the existing PowerPoint instance. Do not
    // alter security, captions, visibility, or documents in a shared session.
    let collection = match kind {
        "word" => "Documents",
        "excel" => "Workbooks",
        "powerpoint" => "Presentations",
        _ => bail!("Unknown Office application"),
    };
    ensure!(
        !app.visible()? && app.object(collection)?.int("Count")? == 0,
        "Office is already open."
    );
    let result = (|| -> Result<()> {
        let hwnd = match kind {
            "word" => {
                let tag = format!("RustyPDFConverter_{:x}", std::process::id());
                app.set("Caption", tag.as_str())?;
                lifecycle::caption_window(&tag)
            }
            "excel" => HWND(app.int("Hwnd")? as isize as _),
            _ => lifecycle::ppt_window(),
        };
        lifecycle::record(hwnd, dir);
        match kind {
            "word" => word(&app, src, out, small),
            "excel" => excel(&app, src, out, fit, small),
            "powerpoint" => powerpoint(&app, src, out),
            _ => bail!("Unknown Office application"),
        }
    })();
    if result.is_ok() {
        lifecycle::marker(dir, "office.done", "ok");
    }
    // All document references have gone out of scope before Quit.
    match kind {
        "word" => {
            let _ = app.call("Quit", vec![0.into()]);
        }
        "excel" => {
            let _ = app.call("Quit", vec![]);
        }
        _ => {
            if app
                .object("Presentations")
                .and_then(|d| d.int("Count"))
                .ok()
                == Some(0)
                && !app.visible().unwrap_or(true)
            {
                let _ = app.call("Quit", vec![]);
            }
        }
    }
    result
}

pub fn worker(args: &[String]) -> Result<()> {
    let [kind, src, out, fit, quality] = args else {
        bail!("Invalid Office worker arguments")
    };
    // Validate private entry independently. A command-line invocation must
    // never bypass the preflight or direct output into an unrelated folder.
    let source = crate::guard::local_path(Path::new(src))?;
    let target = crate::guard::local_path(Path::new(out))?;
    let dir = source.parent().context("Missing Office work directory")?;
    let root = dir.parent().context("Missing Office job directory")?;
    let temp = crate::guard::local_path(&std::env::temp_dir())?;
    let ext = crate::ext(&source);
    ensure!(
        Path::new(src) == source
            && Path::new(out) == target
            && root.parent() == Some(temp.as_path())
            && root
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("rusty-pdf-"))
            && dir == std::env::current_dir()?
            && target == dir.join("result.pdf")
            && !target.try_exists()?
            && source
                .file_stem()
                .is_some_and(|stem| stem == "input" || stem == "detached")
            && super::safety::microsoft_allowed(&ext)
            && super::kind(&ext) == Some(kind.as_str())
            && matches!(fit.as_str(), "1" | "0")
            && matches!(quality.as_str(), "high" | "max" | "small"),
        "Invalid Office paths"
    );
    let _input_lock = crate::guard::input(&source)?;
    super::safety::inspect(&source, &ext, &std::sync::atomic::AtomicBool::new(false))?;
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    }
    let result = automate(kind, src, out, dir, fit == "1", quality == "small");
    if let Err(error) = &result {
        lifecycle::marker(dir, "office.err", &format!("{error:#}"));
    }
    unsafe {
        CoUninitialize();
    }
    result
}
