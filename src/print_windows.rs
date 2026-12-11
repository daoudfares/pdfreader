//! Printing on Windows: the print dialog of the system, then every page sent
//! to the printer as an image.

use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::ptr::null;

use eframe::egui::ColorImage;
use windows_sys::Win32::Foundation::GlobalFree;
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteDC, GDI_ERROR, GetDeviceCaps,
    HALFTONE, HDC, HORZRES, SRCCOPY, SetStretchBltMode, StretchDIBits, VERTRES,
};
use windows_sys::Win32::Storage::Xps::{AbortDoc, DOCINFOW, EndDoc, EndPage, StartDocW, StartPage};
use windows_sys::Win32::UI::Controls::Dialogs::{
    PD_HIDEPRINTTOFILE, PD_NOSELECTION, PD_PAGENUMS, PD_RETURNDC, PD_USEDEVMODECOPIESANDCOLLATE,
    PRINTDLGW, PrintDlgW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;

/// Whether this system can print: the window offers it only then.
pub const AVAILABLE: bool = true;

/// Pages are drawn for the printer at no more than this many dots per inch:
/// beyond, they only take longer.
const MAX_DPI: f32 = 300.0;
const POINTS_PER_INCH: f32 = 72.0;
/// And at no more than this many pixels, whatever the size of the paper.
const MAX_PIXELS: f32 = 40_000_000.0;

/// A printer set up to receive a document.
pub struct Device(HDC);

// A device context is not tied to the thread that made it, as long as one
// thread at a time uses it: this one is handed to the worker and stays there.
unsafe impl Send for Device {}

impl Drop for Device {
    fn drop(&mut self) {
        unsafe { DeleteDC(self.0) };
    }
}

impl Device {
    /// The printer called `name`, with its default settings.
    #[cfg(test)]
    pub fn open(name: &str) -> Option<Self> {
        use windows_sys::Win32::Graphics::Gdi::CreateDCW;

        let (driver, name) = (wide("WINSPOOL"), wide(name));
        let device = unsafe { CreateDCW(driver.as_ptr(), name.as_ptr(), null(), null()) };
        (!device.is_null()).then_some(Self(device))
    }
}

/// What the reader chose in the print dialog.
pub struct Request {
    device: Device,
    /// First and last page, counted from 0.
    pages: RangeInclusive<usize>,
    /// Shown in the queue of the printer.
    name: String,
    /// The file a printer that writes files is told to write, instead of
    /// asking where.
    output: Option<PathBuf>,
}

impl Request {
    pub fn page_count(&self) -> usize {
        self.pages.clone().count()
    }

    #[cfg(test)]
    pub fn to_file(device: Device, pages: RangeInclusive<usize>, output: PathBuf) -> Self {
        Self {
            device,
            pages,
            name: "pdfreader test".into(),
            output: Some(output),
        }
    }
}

/// Shows the print dialog of Windows for a document of `page_count` pages.
/// `None` when the reader cancels it. Call from the thread of the window.
pub fn ask(page_count: usize, name: &str) -> Option<Request> {
    let last = page_count.clamp(1, u16::MAX as usize) as u16;
    let mut dialog = PRINTDLGW {
        lStructSize: size_of::<PRINTDLGW>() as u32,
        hwndOwner: unsafe { GetActiveWindow() },
        // Copies are left to the printer: it gets each page once.
        Flags: PD_RETURNDC | PD_NOSELECTION | PD_HIDEPRINTTOFILE | PD_USEDEVMODECOPIESANDCOLLATE,
        nFromPage: 1,
        nToPage: last,
        nMinPage: 1,
        nMaxPage: last,
        nCopies: 1,
        ..Default::default()
    };
    let accepted = unsafe { PrintDlgW(&mut dialog) } != 0;
    // The dialog also hands over its description of the printer, not needed
    // once the device is open.
    for handle in [dialog.hDevMode, dialog.hDevNames] {
        if !handle.is_null() {
            unsafe { GlobalFree(handle) };
        }
    }
    if dialog.hDC.is_null() {
        return None;
    }
    let device = Device(dialog.hDC);
    if !accepted {
        return None;
    }
    let pages = if dialog.Flags & PD_PAGENUMS != 0 {
        let first = dialog.nFromPage.clamp(1, last);
        let end = dialog.nToPage.clamp(first, last);
        first as usize - 1..=end as usize - 1
    } else {
        0..=page_count.saturating_sub(1)
    };
    Some(Request {
        device,
        pages,
        name: name.to_owned(),
        output: None,
    })
}

/// How a page goes on the paper.
#[derive(Debug, PartialEq)]
pub struct Placement {
    /// Pixels per point to draw the page at.
    pub scale: f32,
    /// Quarter turns clockwise to draw it with.
    pub turns: u8,
    /// Left, top, width and height it takes, in dots of the printer, from
    /// the top left of what the printer can reach.
    area: [i32; 4],
}

/// Fits a page of `size` points in the `printable` dots of a sheet, centred,
/// turned if that is the way it fills the sheet best.
fn place(size: (f32, f32), printable: (i32, i32)) -> Placement {
    let sheet = (printable.0.max(1) as f32, printable.1.max(1) as f32);
    let turned = (size.0 > size.1) != (sheet.0 > sheet.1);
    let (width, height) = if turned { (size.1, size.0) } else { size };
    let dots_per_point = (sheet.0 / width).min(sheet.1 / height);
    let on_paper = ((width * dots_per_point).round(), (height * dots_per_point).round());
    Placement {
        scale: dots_per_point
            .min(MAX_DPI / POINTS_PER_INCH)
            .min((MAX_PIXELS / (width * height)).sqrt()),
        turns: turned as u8,
        area: [
            ((sheet.0 - on_paper.0) / 2.0).round() as i32,
            ((sheet.1 - on_paper.1) / 2.0).round() as i32,
            on_paper.0 as i32,
            on_paper.1 as i32,
        ],
    }
}

/// A document being printed. Dropped before [`Run::finish`], it is withdrawn
/// from the printer.
pub struct Run {
    device: Device,
    pages: RangeInclusive<usize>,
    done: usize,
    finished: bool,
}

impl Run {
    pub fn begin(request: Request) -> Result<Self, String> {
        let name = wide(&request.name);
        let output = request.output.map(|path| wide(&path.to_string_lossy()));
        let document = DOCINFOW {
            cbSize: size_of::<DOCINFOW>() as i32,
            lpszDocName: name.as_ptr(),
            lpszOutput: output.as_ref().map_or(null(), |output| output.as_ptr()),
            lpszDatatype: null(),
            fwType: 0,
        };
        if unsafe { StartDocW(request.device.0, &document) } <= 0 {
            return Err("l'imprimante a refusé le document.".into());
        }
        Ok(Self {
            device: request.device,
            pages: request.pages,
            done: 0,
            finished: false,
        })
    }

    /// The page to print next, counted from 0, while some are left.
    pub fn next_page(&self) -> Option<usize> {
        let next = self.pages.start() + self.done;
        (next <= *self.pages.end()).then_some(next)
    }

    /// Pages printed, and pages to print in all.
    pub fn progress(&self) -> (usize, usize) {
        (self.done, self.pages.clone().count())
    }

    /// How a page of `size` points goes on the paper of this printer.
    pub fn placement(&self, size: (f32, f32)) -> Placement {
        let printable = unsafe {
            (
                GetDeviceCaps(self.device.0, HORZRES as i32),
                GetDeviceCaps(self.device.0, VERTRES as i32),
            )
        };
        place(size, printable)
    }

    /// Prints `image`, the page [`Run::next_page`] drawn as `placement` asks.
    pub fn print(&mut self, image: &ColorImage, placement: &Placement) -> Result<(), String> {
        let [width, height] = image.resolution();
        // Windows wants blue first, and the bottom row first.
        let pixels: Vec<u8> = image
            .as_raw()
            .chunks_exact(4 * width.max(1))
            .rev()
            .flat_map(|row| row.as_chunks::<4>().0)
            .flat_map(|pixel| [pixel[2], pixel[1], pixel[0], 255])
            .collect();
        let description = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: height as i32,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let device = self.device.0;
        let [left, top, on_paper_width, on_paper_height] = placement.area;
        let failed = || format!("la page {} n'a pas pu être envoyée.", self.pages.start() + self.done + 1);
        unsafe {
            if StartPage(device) <= 0 {
                return Err(failed());
            }
            SetStretchBltMode(device, HALFTONE);
            let rows = StretchDIBits(
                device,
                left,
                top,
                on_paper_width,
                on_paper_height,
                0,
                0,
                width as i32,
                height as i32,
                pixels.as_ptr().cast(),
                &description,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
            let ended = EndPage(device);
            if rows == 0 || rows == GDI_ERROR || ended <= 0 {
                return Err(failed());
            }
        }
        self.done += 1;
        Ok(())
    }

    /// Hands the document over to the printer.
    pub fn finish(mut self) -> Result<(), String> {
        self.finished = true;
        if unsafe { EndDoc(self.device.0) } <= 0 {
            return Err("l'imprimante n'a pas accepté la fin du document.".into());
        }
        Ok(())
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        if !self.finished {
            unsafe { AbortDoc(self.device.0) };
        }
    }
}

/// `text` as Windows takes it: UTF-16, ended by a zero.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// Kept here so that no test can reach a printer that uses paper.
#[cfg(test)]
pub const FILE_PRINTER: &str = "Microsoft Print to PDF";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_fills_the_sheet_and_is_centred() {
        // A4 on an A4 sheet at 600 dots per inch, with 100 dots out of reach
        // all around.
        let placement = place((595.0, 842.0), (4760, 6816));
        assert_eq!(placement.turns, 0);
        let [left, top, width, height] = placement.area;
        assert_eq!((width, top), (4760, 40));
        assert_eq!(left, 0);
        assert_eq!(height, 6736);
        // Drawn at 300 dots per inch, not 600.
        assert_eq!(placement.scale, MAX_DPI / POINTS_PER_INCH);
    }

    #[test]
    fn a_wide_page_is_turned_on_a_tall_sheet() {
        let placement = place((842.0, 595.0), (4760, 6816));
        assert_eq!(placement.turns, 1);
        assert_eq!(placement.area, [0, 40, 4760, 6736]);
        let unturned = place((842.0, 595.0), (6816, 4760));
        assert_eq!(unturned.turns, 0);
    }

    #[test]
    fn a_very_large_page_is_drawn_with_fewer_pixels() {
        // A0 on a plotter: 300 dots per inch would be 139 million pixels.
        let placement = place((2384.0, 3370.0), (19_866, 28_083));
        let pixels = 2384.0 * 3370.0 * placement.scale * placement.scale;
        assert!((pixels - MAX_PIXELS).abs() < 1000.0, "{pixels}");
    }
}
