//! Phoenix's message box through UI Automation, as a screen reader sees it:
//! Phoenix draws its interface with GPUI and describes it with AccessKit, so
//! the message box is an Edit element with the Text pattern. Checks read
//! the box's text and caret here, and what a plugin typed.

use crate::files::Result;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::{
    Foundation::HWND,
    System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx},
    UI::Accessibility::{
        CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTextPattern, IUIAutomationTextRange,
        TextPatternRangeEndpoint_End, TextPatternRangeEndpoint_Start, TreeScope_Descendants, UIA_ControlTypePropertyId,
        UIA_EditControlTypeId, UIA_TextPatternId,
    },
};

/// A message box found in a window.
pub struct MessageBox {
    element: IUIAutomationElement,
    text: IUIAutomationTextPattern,
}

/// What the message box holds: its text, and the selection as offsets in
/// UTF-16 code units (equal when it is only the caret).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contents {
    pub text: String,
    pub start: usize,
    pub end: usize,
}

fn error(what: &str) -> impl Fn(windows::core::Error) -> String + '_ {
    move |error| format!("{what}: {error}")
}

impl MessageBox {
    /// The first Edit element in `window` that has the Text pattern.
    pub fn find(window: HWND) -> Result<Self> {
        // SAFETY: COM calls on this thread, which joins the multithreaded
        // apartment; every interface is released when dropped.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let automation: IUIAutomation =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).map_err(error("UI Automation"))?;
            let root = automation.ElementFromHandle(window).map_err(error("the window's element"))?;
            let condition = automation
                .CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(UIA_EditControlTypeId.0))
                .map_err(error("a condition"))?;
            // Phoenix builds its accessibility tree once it is first asked,
            // with its next frame.
            let mut found = None;
            for _ in 0..40 {
                if let Ok(element) = root.FindFirst(TreeScope_Descendants, &condition) {
                    found = Some(element);
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            let element = found.ok_or_else(|| {
                let children = automation
                    .CreateTrueCondition()
                    .and_then(|all| root.FindAll(TreeScope_Descendants, &all))
                    .and_then(|all| all.Length())
                    .unwrap_or(-1);
                format!("no text field in the window, of {children} elements")
            })?;
            let text = element
                .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                .map_err(error("the text field's Text pattern"))?;
            Ok(Self { element, text })
        }
    }

    /// Where it is on screen: left, top, right and bottom, physical pixels.
    pub fn rect(&self) -> Option<(i32, i32, i32, i32)> {
        // SAFETY: a property read of a live element.
        unsafe { self.element.CurrentBoundingRectangle().ok().map(|rect| (rect.left, rect.top, rect.right, rect.bottom)) }
    }

    /// Its text and selection. Phoenix describes itself anew with each
    /// frame, and a call that meets that fails: it is asked again.
    pub fn contents(&self) -> Result<Contents> {
        for _ in 0..5 {
            if let Ok(contents) = self.contents_now() {
                return Ok(contents);
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        self.contents_now()
    }

    fn contents_now(&self) -> Result<Contents> {
        // SAFETY: COM calls on live interfaces.
        unsafe {
            let document = self.text.DocumentRange().map_err(error("the document range"))?;
            let text = document.GetText(-1).map_err(error("the text"))?.to_string();
            let selections = self.text.GetSelection().map_err(error("the selection"))?;
            if selections.Length().unwrap_or(0) == 0 {
                let end = text.encode_utf16().count();
                return Ok(Contents { text, start: end, end });
            }
            let selection = selections.GetElement(0).map_err(error("the first selection"))?;
            let start = offset(&document, &selection, TextPatternRangeEndpoint_Start)?;
            let end = offset(&document, &selection, TextPatternRangeEndpoint_End)?;
            Ok(Contents { text, start, end })
        }
    }
}

/// How many UTF-16 code units of `document` come before `endpoint` of `range`.
unsafe fn offset(
    document: &IUIAutomationTextRange,
    range: &IUIAutomationTextRange,
    endpoint: windows::Win32::UI::Accessibility::TextPatternRangeEndpoint,
) -> Result<usize> {
    // SAFETY: COM calls on live interfaces.
    unsafe {
        let before = document.Clone().map_err(error("a range"))?;
        before.MoveEndpointByRange(TextPatternRangeEndpoint_End, range, endpoint).map_err(error("a range's end"))?;
        Ok(before.GetText(-1).map_err(error("the text before"))?.len())
    }
}
