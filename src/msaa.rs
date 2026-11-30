// msaa.rs — the second accessibility tree, via oleacc/IAccessible.
//
// UIA is the primary view, but some VCL/SAL and legacy providers expose roles
// (BUTTONDROPDOWN, BUTTONMENU, SPLITBUTTON, ...) only through MSAA. This is an
// opt-in diagnostic command: it walks IAccessible directly instead of the UIA
// LegacyIAccessible bridge, so a missing role can be attributed to the bridge
// rather than to the provider.
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use windows::core::{Interface, VARIANT};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::UI::Accessibility::{AccessibleObjectFromWindow, IAccessible};
use windows::Win32::UI::WindowsAndMessaging::OBJID_CLIENT;

const MAX_NODES: usize = 800;
const MAX_DEPTH: usize = 8;

pub fn dump(selector: &str) -> Result<Value> {
    let hwnd = crate::win::resolve_window(selector)?;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let root = object_from_window(hwnd)?;
    let mut count = 0usize;
    let nodes = walk(&root, 0, &mut count).unwrap_or_else(|e| {
        json!([{"error": e.to_string(), "role_id": -1}])
    });
    Ok(json!({
        "schema": "cua-msaa-v1",
        "window": selector,
        "hwnd": hwnd.0 as isize,
        "count": count,
        "truncated": count >= MAX_NODES,
        "nodes": nodes,
        "note": "native IAccessible/oleacc tree; use `cua state --patterns` for the UIA tree",
    }))
}

fn object_from_window(hwnd: HWND) -> Result<IAccessible> {
    let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
    unsafe {
        AccessibleObjectFromWindow(
            hwnd,
            OBJID_CLIENT.0 as u32,
            &IAccessible::IID,
            &mut raw,
        )
        .context("AccessibleObjectFromWindow(OBJID_CLIENT)")?;
        if raw.is_null() {
            bail!("oleacc returned a null IAccessible");
        }
        Ok(IAccessible::from_raw(raw))
    }
}

fn walk(acc: &IAccessible, depth: usize, count: &mut usize) -> Result<Value> {
    if *count >= MAX_NODES {
        return Ok(json!([]));
    }
    *count += 1;
    let self_var = VARIANT::from(0i32);
    let name = unsafe { acc.get_accName(&self_var) }
        .map(|b| b.to_string())
        .unwrap_or_default();
    let role_id = unsafe { acc.get_accRole(&self_var) }
        .ok()
        .and_then(|v| i32::try_from(&v).ok())
        .unwrap_or(-1);
    let mut left = 0i32;
    let mut top = 0i32;
    let mut width = 0i32;
    let mut height = 0i32;
    let _ = unsafe { acc.accLocation(&mut left, &mut top, &mut width, &mut height, &self_var) };
    let child_count = unsafe { acc.accChildCount() }.unwrap_or(0).max(0) as usize;
    let mut children = Vec::new();
    if depth < MAX_DEPTH {
        for i in 1..=(child_count as i32) {
            if *count >= MAX_NODES {
                break;
            }
            let child_var = VARIANT::from(i as i32);
            let Ok(dispatch) = (unsafe { acc.get_accChild(&child_var) }) else {
                // Simple elements have no child object; their name/role live on
                // the parent and are addressed by the child id.
                *count += 1;
                if let Some(node) = simple_child(acc, &child_var, i as i32) {
                    children.push(node);
                }
                continue;
            };
            let Ok(child) = dispatch.cast::<IAccessible>() else {
                *count += 1;
                if let Some(node) = simple_child(acc, &child_var, i as i32) {
                    children.push(node);
                }
                continue;
            };
            if let Ok(node) = walk(&child, depth + 1, count) {
                if let Some(mut obj) = node.as_array().and_then(|a| a.first()).cloned() {
                    if obj.get("name").and_then(|v| v.as_str()).unwrap_or("").is_empty() {
                        if let Some(simple) = simple_child(acc, &child_var, i as i32) {
                            for key in ["name", "role", "role_id", "child_id", "rect"] {
                                if let Some(value) = simple.get(key) {
                                    obj[key] = value.clone();
                                }
                            }
                        }
                    }
                    children.push(obj);
                }
            }
        }
    }
    let mut node = json!({
        "name": name,
        "role_id": role_id,
        "role": role_name(role_id),
        "rect": [left, top, width, height],
        "children": children,
    });
    if node["children"].as_array().map(|a| a.is_empty()).unwrap_or(false) {
        node.as_object_mut().unwrap().remove("children");
    }
    Ok(json!([node]))
}

fn simple_child(acc: &IAccessible, child: &VARIANT, id: i32) -> Option<Value> {
    let name = unsafe { acc.get_accName(child) }.ok().map(|b| b.to_string()).unwrap_or_default();
    let role_id = unsafe { acc.get_accRole(child) }
        .ok()
        .and_then(|v| i32::try_from(&v).ok())
        .unwrap_or(0);
    let (mut left, mut top, mut width, mut height) = (0i32, 0i32, 0i32, 0i32);
    let rect = unsafe { acc.accLocation(&mut left, &mut top, &mut width, &mut height, child) }
        .ok()
        .map(|_| (left, top, width, height));
    let mut node = json!({
        "name": name,
        "role_id": role_id,
        "role": role_name(role_id),
        "child_id": id,
    });
    if let Some((l, t, w, h)) = rect {
        node["rect"] = json!([l, t, w, h]);
    }
    Some(node)
}

fn role_name(role: i32) -> Value {
    let name = match role {
        0x01 => "TITLEBAR",
        0x02 => "MENUBAR",
        0x03 => "SCROLLBAR",
        0x04 => "GRIP",
        0x05 => "SOUND",
        0x06 => "CURSOR",
        0x07 => "CARET",
        0x08 => "ALERT",
        0x09 => "WINDOW",
        0x0A => "CLIENT",
        0x0B => "MENUPOPUP",
        0x0C => "MENUITEM",
        0x0D => "TOOLTIP",
        0x0E => "APPLICATION",
        0x0F => "DOCUMENT",
        0x10 => "PANE",
        0x11 => "CHART",
        0x12 => "DIALOG",
        0x13 => "BORDER",
        0x14 => "GROUPING",
        0x15 => "SEPARATOR",
        0x16 => "TOOLBAR",
        0x17 => "STATUSBAR",
        0x18 => "TABLE",
        0x19 => "COLUMNHEADER",
        0x1A => "ROWHEADER",
        0x1B => "COLUMN",
        0x1C => "ROW",
        0x1D => "CELL",
        0x1E => "LINK",
        0x1F => "HELPBALLOON",
        0x20 => "CHARACTER",
        0x21 => "LIST",
        0x22 => "LISTITEM",
        0x23 => "OUTLINE",
        0x24 => "OUTLINEITEM",
        0x25 => "PAGETAB",
        0x26 => "PROPERTYPAGE",
        0x27 => "INDICATOR",
        0x28 => "GRAPHIC",
        0x29 => "STATICTEXT",
        0x2A => "TEXT",
        0x2B => "PUSHBUTTON",
        0x2C => "CHECKBUTTON",
        0x2D => "RADIOBUTTON",
        0x2E => "COMBOBOX",
        0x2F => "DROPLIST",
        0x30 => "PROGRESSBAR",
        0x31 => "DIAL",
        0x32 => "HOTKEYFIELD",
        0x33 => "SLIDER",
        0x34 => "SPINBUTTON",
        0x35 => "DIAGRAM",
        0x36 => "ANIMATION",
        0x37 => "EQUATION",
        0x38 => "BUTTONDROPDOWN",
        0x39 => "BUTTONMENU",
        0x3A => "BUTTONDROPDOWNGRID",
        0x3B => "WHITESPACE",
        0x3C => "PAGETABLIST",
        0x3D => "CLOCK",
        0x3E => "SPLITBUTTON",
        0x3F => "IPADDRESS",
        0x40 => "OUTLINEBUTTON",
        _ => return Value::Null,
    };
    json!(name)
}
