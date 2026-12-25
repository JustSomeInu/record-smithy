//! Copying: a saved clip as a file, to paste into a chat or a file manager, a picture, and plain text.

use std::path::Path;

use anyhow::{Context, Result, bail};
use image::RgbaImage;

/// Put `path` on the clipboard as a file. May wait for the system, so call it off the GUI thread.
pub fn copy_file(path: &Path) -> Result<()> {
    if !path.is_file() {
        bail!("{} no longer exists", path.display());
    }
    platform::copy_file(path).context("Copying to the clipboard failed")
}

pub fn copy_text(text: &str) -> Result<()> {
    platform::copy_text(text).context("Copying to the clipboard failed")
}

/// Put the picture itself on the clipboard. May take a moment, so call it off the GUI thread.
pub fn copy_image(picture: &RgbaImage) -> Result<()> {
    platform::copy_image(picture).context("Copying to the clipboard failed")
}

#[cfg(any(windows, target_os = "macos"))]
mod platform {
    use std::path::Path;

    use anyhow::Result;
    use image::RgbaImage;

    pub fn copy_file(path: &Path) -> Result<()> {
        Ok(arboard::Clipboard::new()?.set().file_list(&[path])?)
    }

    pub fn copy_text(text: &str) -> Result<()> {
        Ok(arboard::Clipboard::new()?.set_text(text)?)
    }

    pub fn copy_image(picture: &RgbaImage) -> Result<()> {
        let (width, height) = (picture.width() as usize, picture.height() as usize);
        let image = arboard::ImageData { width, height, bytes: picture.as_raw().into() };
        Ok(arboard::Clipboard::new()?.set_image(image)?)
    }
}

/// On Linux the copying program itself hands out the content on request, for as long as it runs or
/// until something else is copied. File managers expect a format of their own besides the usual
/// list of links, so both are offered.
#[cfg(target_os = "linux")]
mod platform {
    use std::path::Path;
    use std::sync::Arc;
    use std::thread;

    use anyhow::{Context, Result, bail};
    use image::RgbaImage;
    use wl_clipboard_rs::copy::{MimeSource, MimeType, Options, Source};
    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{
        Atom, AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, SELECTION_NOTIFY_EVENT,
        SelectionNotifyEvent, SelectionRequestEvent, WindowClass,
    };
    use x11rb::rust_connection::RustConnection;
    use x11rb::wrapper::ConnectionExt as _;

    use crate::recent::file_uri;

    /// Every X server takes requests of this size.
    const CHUNK: usize = 128 * 1024;

    /// Formats and their content, best first.
    type Content = Vec<(&'static str, Vec<u8>)>;

    pub fn copy_file(path: &Path) -> Result<()> {
        offer(file_content(path))
    }

    pub fn copy_text(text: &str) -> Result<()> {
        offer(["UTF8_STRING", "text/plain;charset=utf-8", "text/plain", "STRING"].map(|m| (m, text.into())).to_vec())
    }

    pub fn copy_image(picture: &RgbaImage) -> Result<()> {
        let mut png = std::io::Cursor::new(Vec::new());
        picture.write_to(&mut png, image::ImageFormat::Png)?;
        offer(vec![("image/png", png.into_inner())])
    }

    pub fn file_content(path: &Path) -> Content {
        let uri = file_uri(path);
        vec![
            ("x-special/gnome-copied-files", format!("copy\n{uri}").into_bytes()),
            ("text/uri-list", format!("{uri}\r\n").into_bytes()),
        ]
    }

    fn offer(content: Content) -> Result<()> {
        if crate::hotkeys::is_wayland() && offer_wayland(&content).is_ok() {
            return Ok(());
        }
        // Also reaches Wayland apps, through the compositor's X11 support, where the desktop has
        // no clipboard access for background programs (GNOME).
        offer_x11(content)
    }

    fn offer_wayland(content: &Content) -> Result<()> {
        let sources = content
            .iter()
            .map(|(mime, data)| MimeSource {
                source: Source::Bytes(data.clone().into_boxed_slice()),
                mime_type: MimeType::Specific((*mime).into()),
            })
            .collect();
        // Serves requests on a thread of its own.
        Ok(Options::new().copy_multi(sources)?)
    }

    fn offer_x11(content: Content) -> Result<()> {
        let (conn, screen) = x11rb::connect(None)?;
        let root = conn.setup().roots.get(screen).context("no X11 screen")?;
        let window = conn.generate_id()?;
        let aux = CreateWindowAux::new();
        conn.create_window(0, window, root.root, 0, 0, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &aux)?;
        let atom = |name: &str| -> Result<Atom> { Ok(conn.intern_atom(false, name.as_bytes())?.reply()?.atom) };
        let (clipboard, targets) = (atom("CLIPBOARD")?, atom("TARGETS")?);
        let offered = content.into_iter().map(|(m, d)| Ok((atom(m)?, d))).collect::<Result<Vec<_>>>()?;
        conn.set_selection_owner(window, clipboard, x11rb::CURRENT_TIME)?;
        if conn.get_selection_owner(clipboard)?.reply()?.owner != window {
            bail!("another program holds the clipboard");
        }
        let conn = Arc::new(conn);
        // Ends when something else is copied, or with the program.
        thread::Builder::new().name("clipboard".into()).spawn(move || {
            while let Ok(event) = conn.wait_for_event() {
                match event {
                    Event::SelectionRequest(r) => {
                        let _ = answer(&conn, &r, targets, &offered);
                    }
                    Event::SelectionClear(_) => break,
                    _ => {}
                }
            }
        })?;
        Ok(())
    }

    fn answer(
        conn: &RustConnection,
        r: &SelectionRequestEvent,
        targets: Atom,
        offered: &[(Atom, Vec<u8>)],
    ) -> Result<()> {
        // Very old programs leave the property empty and mean the target.
        let property = if r.property == x11rb::NONE { r.target } else { r.property };
        let done = if r.target == targets {
            let list: Vec<Atom> = std::iter::once(targets).chain(offered.iter().map(|(a, _)| *a)).collect();
            conn.change_property32(PropMode::REPLACE, r.requestor, property, AtomEnum::ATOM, &list)?;
            true
        } else if let Some((kind, data)) = offered.iter().find(|(a, _)| *a == r.target) {
            // A picture can be larger than what fits into one request.
            let (first, rest) = data.split_at(data.len().min(CHUNK));
            conn.change_property8(PropMode::REPLACE, r.requestor, property, *kind, first)?;
            for part in rest.chunks(CHUNK) {
                conn.change_property8(PropMode::APPEND, r.requestor, property, *kind, part)?;
            }
            true
        } else {
            false
        };
        let reply = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: r.time,
            requestor: r.requestor,
            selection: r.selection,
            target: r.target,
            property: if done { property } else { x11rb::NONE },
        };
        conn.send_event(false, r.requestor, EventMask::NO_EVENT, reply)?;
        conn.flush()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_clip_is_reported() {
        assert!(copy_file(Path::new("/no/such/clip.mp4")).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn files_are_offered_to_apps_and_file_managers() {
        let got = platform::file_content(Path::new("/v/A b.mp4"));
        assert_eq!(got[0], ("x-special/gnome-copied-files", b"copy\nfile:///v/A%20b.mp4".to_vec()));
        assert_eq!(got[1], ("text/uri-list", b"file:///v/A%20b.mp4\r\n".to_vec()));
    }

    /// `xvfb-run cargo test -- --ignored x11`
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "needs an X server"]
    fn x11_clipboard_hands_out_the_file_until_something_else_is_copied() {
        use x11rb::connection::Connection;
        use x11rb::protocol::Event;
        use x11rb::protocol::xproto::{ConnectionExt as _, CreateWindowAux, WindowClass};
        let paste = |format: &str| -> Option<Vec<u8>> {
            let (conn, screen) = x11rb::connect(None).unwrap();
            let root = conn.setup().roots[screen].root;
            let win = conn.generate_id().unwrap();
            let aux = CreateWindowAux::new();
            conn.create_window(0, win, root, 0, 0, 1, 1, 0, WindowClass::INPUT_ONLY, 0, &aux).unwrap();
            let atom = |n: &str| conn.intern_atom(false, n.as_bytes()).unwrap().reply().unwrap().atom;
            let (sel, kind, prop) = (atom("CLIPBOARD"), atom(format), atom("PASTE"));
            conn.convert_selection(win, sel, kind, prop, x11rb::CURRENT_TIME).unwrap();
            conn.flush().unwrap();
            let Event::SelectionNotify(n) = conn.wait_for_event().unwrap() else { panic!("unexpected event") };
            (n.property != x11rb::NONE)
                .then(|| conn.get_property(false, win, prop, 0u32, 0, 9_999_999).unwrap().reply().unwrap().value)
        };
        let file = tempfile::Builder::new().suffix(" clip.mp4").tempfile().unwrap();
        copy_file(file.path()).unwrap();
        let uri = crate::recent::file_uri(file.path());
        for _ in 0..2 {
            assert_eq!(paste("text/uri-list").unwrap(), format!("{uri}\r\n").into_bytes());
            assert_eq!(paste("x-special/gnome-copied-files").unwrap(), format!("copy\n{uri}").into_bytes());
        }
        assert_eq!(paste("TARGETS").unwrap().len(), 3 * 4);
        assert_eq!(paste("image/png"), None);
        // Noise does not compress, so this takes several requests.
        let mut seed = 1u32;
        let noise = RgbaImage::from_fn(700, 500, |_, _| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let [r, g, b, _] = seed.to_be_bytes();
            image::Rgba([r, g, b, 255])
        });
        copy_image(&noise).unwrap();
        let png = paste("image/png").unwrap();
        assert!(png.len() > 500_000, "{}", png.len());
        assert_eq!(image::load_from_memory(&png).unwrap().to_rgba8(), noise);
        copy_text("report ä").unwrap();
        assert_eq!(paste("UTF8_STRING").unwrap(), "report ä".as_bytes());
        assert_eq!(paste("text/uri-list"), None);
    }
}
