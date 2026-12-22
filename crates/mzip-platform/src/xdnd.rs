//! GPUI's X11 backend currently only receives drops. Offer a copy-only URI list
//! on a separate connection while GPUI owns the implicit mouse grab.
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use x11rb::{
    CURRENT_TIME, NONE,
    connection::Connection,
    protocol::{Event, xproto::*},
    wrapper::ConnectionExt as _,
};

x11rb::atom_manager! {
    Atoms: Cookies {
        XdndAware, XdndEnter, XdndLeave, XdndPosition, XdndStatus,
        XdndActionCopy, XdndDrop, XdndFinished, XdndSelection,
        TARGETS, UriList: b"text/uri-list",
    }
}
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn uri_list(paths: &[PathBuf]) -> Result<String> {
    let mut text = String::new();
    for path in paths {
        let url =
            url::Url::from_file_path(std::path::absolute(path)?).map_err(|()| "invalid path")?;
        text.push_str(url.as_str());
        text.push_str("\r\n");
    }
    Ok(text)
}

fn receiver(
    c: &impl Connection,
    a: &Atoms,
    origin: Window,
    mut win: Window,
) -> Result<(Window, u32)> {
    for _ in 0..16 {
        if win == NONE || win == origin {
            break;
        }
        let prop = c
            .get_property(false, win, a.XdndAware, AtomEnum::ANY, 0, 1)?
            .reply()?;
        if let Some(version) = prop
            .value32()
            .and_then(|mut v| v.next())
            .filter(|&v| v >= 3)
        {
            return Ok((win, version.min(5)));
        }
        win = c.query_pointer(win)?.reply()?.child;
    }
    Ok((NONE, 0))
}

fn serve(c: &impl Connection, a: &Atoms, req: SelectionRequestEvent, uris: &[u8]) -> Result<()> {
    let mut property = if req.property == NONE {
        req.target
    } else {
        req.property
    };
    if req.target == a.UriList {
        c.change_property8(PropMode::REPLACE, req.requestor, property, a.UriList, uris)?;
    } else if req.target == a.TARGETS {
        c.change_property32(
            PropMode::REPLACE,
            req.requestor,
            property,
            AtomEnum::ATOM,
            &[a.TARGETS, a.UriList],
        )?;
    } else {
        property = NONE;
    }
    let reply = SelectionNotifyEvent {
        response_type: SELECTION_NOTIFY_EVENT,
        sequence: 0,
        time: req.time,
        requestor: req.requestor,
        selection: req.selection,
        target: req.target,
        property,
    };
    c.send_event(false, req.requestor, EventMask::NO_EVENT, reply)?;
    c.flush()?;
    Ok(())
}

/// Run on a worker thread. Never claim the regular clipboard or grab input.
pub fn copy(origin: Window, paths: &[PathBuf]) -> Result<()> {
    let uris = uri_list(paths)?;
    let (c, _) = x11rb::connect(None)?;
    let atoms = Atoms::new(&c)?.reply()?;
    let root = c.get_geometry(origin)?.reply()?.root;
    let source = c.generate_id()?;
    c.create_window(
        x11rb::COPY_DEPTH_FROM_PARENT,
        source,
        root,
        0,
        0,
        1,
        1,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new(),
    )?;
    let send = |to, kind, b, d, e, f| -> Result<()> {
        c.send_event(
            false,
            to,
            EventMask::NO_EVENT,
            ClientMessageEvent::new(32, to, kind, [source, b, d, e, f]),
        )?;
        c.flush()?;
        Ok(())
    };
    let mut target = NONE;
    let mut accepted = false;
    let mut dropped = false;
    let mut deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        while let Some(event) = c.poll_for_event()? {
            match event {
                Event::ClientMessage(ev)
                    if ev.window == source && ev.data.as_data32()[0] == target =>
                {
                    if ev.type_ == atoms.XdndFinished && dropped {
                        return Ok(());
                    }
                    if ev.type_ == atoms.XdndStatus {
                        let data = ev.data.as_data32();
                        accepted = data[1] & 1 != 0 && data[4] == atoms.XdndActionCopy;
                    }
                }
                Event::SelectionRequest(req)
                    if req.selection == atoms.XdndSelection && req.owner == source =>
                {
                    serve(&c, &atoms, req, uris.as_bytes())?
                }
                Event::SelectionClear(_) => return Ok(()),
                _ => {}
            }
        }
        if !dropped {
            let p = c.query_pointer(root)?.reply()?;
            let (next, version) = receiver(&c, &atoms, origin, p.child)?;
            if next != target {
                if target != NONE {
                    send(target, atoms.XdndLeave, 0, 0, 0, 0)?;
                }
                target = next;
                accepted = false;
                if target != NONE {
                    c.set_selection_owner(source, atoms.XdndSelection, CURRENT_TIME)?;
                    send(target, atoms.XdndEnter, version << 24, atoms.UriList, 0, 0)?;
                }
            }
            if !p.mask.contains(KeyButMask::BUTTON1) {
                if !accepted {
                    break;
                }
                send(target, atoms.XdndDrop, 0, CURRENT_TIME, 0, 0)?;
                dropped = true;
                deadline = Instant::now() + Duration::from_secs(5);
            } else if target != NONE {
                let pos = u32::from(u16::from_ne_bytes(p.root_x.to_ne_bytes())) << 16
                    | u32::from(u16::from_ne_bytes(p.root_y.to_ne_bytes()));
                send(
                    target,
                    atoms.XdndPosition,
                    0,
                    pos,
                    CURRENT_TIME,
                    atoms.XdndActionCopy,
                )?;
            }
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    if target != NONE && !dropped {
        send(target, atoms.XdndLeave, 0, 0, 0, 0)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn uri_list_escapes_separators() {
        let list = super::uri_list(&["/tmp/a #1.zip".into(), "/tmp/\nb".into()]).unwrap();
        assert_eq!(list, "file:///tmp/a%20%231.zip\r\nfile:///tmp/%0Ab\r\n");
    }
}
