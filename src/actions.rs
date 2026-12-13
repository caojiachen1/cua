// actions.rs — the generic UIA pattern-action contract.
//
// Named commands (toggle, select, expand, …) cover the common cases, but an
// agent that has just read a tree still cannot ask "what can this element do"
// or drive a provider-specific pattern (Scroll, Transform, Window, Dock,
// MultipleView, SynchronizedInput) without a dedicated CLI verb. This module
// exposes the same list/schema/perform trio the native harness uses, with
// exact Pattern.Action names and JSON-Schema arguments.
//
// Action names are resolved against the element's *supported* patterns at call
// time. That matters for SetValue, which exists on both ValuePattern and
// RangeValuePattern: the schema accepts a string or a finite number and the
// implementation picks the pattern the control actually exposes instead of
// blindly trying ValuePattern first.
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Map, Value};
use uiautomation::patterns::{
    UIDockPattern, UIExpandCollapsePattern, UIInvokePattern, UIMultipleViewPattern,
    UIRangeValuePattern, UIScrollItemPattern, UIScrollPattern, UISelectionItemPattern,
    UITogglePattern, UITransformPattern, UIValuePattern, UIVirtualizedItemPattern, UIWindowPattern,
};
use uiautomation::types::{DockPosition, ScrollAmount, WindowVisualState};

/// Exact action names advertised by `listActions`. They are deliberately
/// pattern-independent: an element returns only the subset its patterns offer.
pub fn supported_names() -> &'static [&'static str] {
    &[
        "Invoke",
        "Toggle",
        "Select",
        "AddToSelection",
        "RemoveFromSelection",
        "Expand",
        "Collapse",
        "ScrollIntoView",
        "SetValue",
        "Scroll",
        "ScrollHorizontal",
        "ScrollVertical",
        "SetScrollPercent",
        "Move",
        "Resize",
        "Rotate",
        "Close",
        "SetWindowVisualState",
        "SetDockPosition",
        "SetCurrentView",
        "Realize",
    ]
}

/// Actions an element actually exposes. Each probe is one cross-process call,
/// so this is reserved for an explicit `actions` request rather than tree
/// serialization.
pub fn names(hwnd: isize, rid: &[i32]) -> Result<Vec<String>> {
    let el = crate::uia::find_by_rid(
        windows::Win32::Foundation::HWND(hwnd as *mut _),
        rid,
    )?;
    let mut out = Vec::new();
    macro_rules! probe {
        ($t:ty, [$($name:literal),+ $(,)?]) => {
            if el.get_pattern::<$t>().is_ok() {
                $(out.push($name.to_string());)+
            }
        };
    }
    probe!(UIInvokePattern, ["Invoke"]);
    probe!(UITogglePattern, ["Toggle"]);
    probe!(
        UISelectionItemPattern,
        ["Select", "AddToSelection", "RemoveFromSelection"]
    );
    probe!(UIExpandCollapsePattern, ["Expand", "Collapse"]);
    probe!(UIScrollItemPattern, ["ScrollIntoView"]);
    if el.get_pattern::<UIValuePattern>().is_ok()
        || el.get_pattern::<UIRangeValuePattern>().is_ok()
    {
        out.push("SetValue".into());
    }
    probe!(
        UIScrollPattern,
        [
            "Scroll",
            "ScrollHorizontal",
            "ScrollVertical",
            "SetScrollPercent"
        ]
    );
    probe!(UITransformPattern, ["Move", "Resize", "Rotate"]);
    probe!(UIWindowPattern, ["Close", "SetWindowVisualState"]);
    probe!(UIDockPattern, ["SetDockPosition"]);
    probe!(UIMultipleViewPattern, ["SetCurrentView"]);
    probe!(UIVirtualizedItemPattern, ["Realize"]);
    Ok(out)
}

/// JSON Schema for one action. The outer object is fixed: one optional
/// `argument` property and no other keys, matching the native contract.
pub fn schema(name: &str) -> Result<Value> {
    if !supported_names().contains(&name) {
        bail!("unknown action '{name}'; use an exact name from cua actions");
    }
    let arg = match name {
        "Invoke" | "Toggle" | "Select" | "AddToSelection" | "RemoveFromSelection" | "Expand"
        | "Collapse" | "ScrollIntoView" | "Close" | "Realize" => {
            json!({"type": "null"})
        }
        "SetValue" => json!({
            "type": ["string", "number"],
            "description": "Text for a ValuePattern control, or a finite number for a RangeValue control."
        }),
        "Scroll" => json!({
            "type": "object",
            "properties": {
                "horizontalAmount": scroll_amount_schema(),
                "verticalAmount": scroll_amount_schema()
            },
            "required": ["horizontalAmount", "verticalAmount"],
            "additionalProperties": false
        }),
        "ScrollHorizontal" | "ScrollVertical" => scroll_amount_schema(),
        "SetScrollPercent" => json!({
            "type": "object",
            "properties": {
                "horizontalPercent": percent_schema(),
                "verticalPercent": percent_schema()
            },
            "required": ["horizontalPercent", "verticalPercent"],
            "additionalProperties": false
        }),
        "Move" => json!({
            "type": "object",
            "properties": {
                "x": {"type": "number", "description": "Screen coordinate in pixels; must be finite."},
                "y": {"type": "number", "description": "Screen coordinate in pixels; must be finite."}
            },
            "required": ["x", "y"],
            "additionalProperties": false
        }),
        "Resize" => json!({
            "type": "object",
            "properties": {
                "width": {"type": "number", "exclusiveMinimum": 0, "description": "Pixel dimension; must be positive."},
                "height": {"type": "number", "exclusiveMinimum": 0, "description": "Pixel dimension; must be positive."}
            },
            "required": ["width", "height"],
            "additionalProperties": false
        }),
        "Rotate" => json!({
            "type": "number",
            "description": "Degrees; positive rotates clockwise and negative counterclockwise; must be finite."
        }),
        "SetWindowVisualState" => json!({
            "type": "string",
            "enum": ["Normal", "Maximized", "Minimized"]
        }),
        "SetDockPosition" => json!({
            "type": "string",
            "enum": ["Top", "Left", "Bottom", "Right", "Fill", "None"]
        }),
        "SetCurrentView" => json!({
            "type": "integer",
            "description": "A 32-bit integer element view ID from the provider."
        }),
        other => bail!("unknown action '{other}'"),
    };
    let has_argument = name != "Invoke"
        && name != "Toggle"
        && name != "Select"
        && name != "AddToSelection"
        && name != "RemoveFromSelection"
        && name != "Expand"
        && name != "Collapse"
        && name != "ScrollIntoView"
        && name != "Close"
        && name != "Realize";
    Ok(json!({
        "type": "object",
        "properties": {"argument": arg},
        "required": if has_argument { json!(["argument"]) } else { json!([]) },
        "additionalProperties": false
    }))
}

fn scroll_amount_schema() -> Value {
    json!({
        "type": "string",
        "enum": ["LargeDecrement", "SmallDecrement", "NoAmount", "LargeIncrement", "SmallIncrement"]
    })
}

fn percent_schema() -> Value {
    json!({
        "type": "number",
        "minimum": -1,
        "maximum": 100,
        "description": "Scroll percentage from 0 to 100, or -1 to leave the axis unchanged."
    })
}

/// Perform one named action. `argument` is the direct JSON argument the
/// schema describes; `None` and JSON null both mean "no argument".
pub fn perform(hwnd: isize, rid: &[i32], name: &str, argument: Option<&Value>) -> Result<String> {
    let hwnd = windows::Win32::Foundation::HWND(hwnd as *mut _);
    let el = crate::uia::find_by_rid(hwnd, rid)?;
    let arg = argument.filter(|v| !v.is_null());
    if !supported_names().contains(&name) {
        bail!("unknown action '{name}'; use an exact name from cua actions");
    }
    if matches!(
        name,
        "Invoke"
            | "Toggle"
            | "Select"
            | "AddToSelection"
            | "RemoveFromSelection"
            | "Expand"
            | "Collapse"
            | "ScrollIntoView"
            | "Close"
            | "Realize"
    ) && arg.is_some()
    {
        bail!("action '{name}' takes no argument (omit it or pass null)");
    }
    let detail = match name {
        "Invoke" => {
            if crate::uia::invoke_element(hwnd, rid)? {
                "invoked via UIA InvokePattern".to_string()
            } else {
                bail!("UNSUPPORTED: the element does not expose InvokePattern");
            }
        }
        "Toggle" => {
            let (d, state) = crate::uia::toggle_element(hwnd, rid)?;
            format!("{d} (now {state})")
        }
        "Select" => {
            let (d, selected) = crate::uia::select_element(hwnd, rid)?;
            format!("{d} (selected={selected})")
        }
        "AddToSelection" => crate::uia::select_add_element(hwnd, rid)?,
        "RemoveFromSelection" => crate::uia::select_remove_element(hwnd, rid)?,
        "Expand" => {
            let (d, state) = crate::uia::expand_element(hwnd, rid)?;
            format!("{d} (now {state})")
        }
        "Collapse" => {
            let (d, state) = crate::uia::collapse_element(hwnd, rid)?;
            format!("{d} (now {state})")
        }
        "ScrollIntoView" => crate::uia::scroll_item_element(hwnd, rid, true)?,
        "SetValue" => {
            let value = match arg {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Number(n)) if n.as_f64().map(f64::is_finite).unwrap_or(false) => {
                    n.to_string()
                }
                Some(_) => bail!("SetValue argument must be a string or a finite number"),
                None => bail!("SetValue requires an argument"),
            };
            crate::uia::set_value_element(hwnd, rid, &value)?
        }
        "Scroll" => {
            let obj = object_arg(name, arg)?;
            let h = scroll_amount(obj.get("horizontalAmount"))?;
            let v = scroll_amount(obj.get("verticalAmount"))?;
            let p = scroll_pattern(&el)?;
            p.scroll(h, v).map_err(|e| anyhow!("Scroll failed: {e}"))?;
            "scrolled via UIA ScrollPattern".to_string()
        }
        "ScrollHorizontal" => {
            let a = scroll_amount(arg)?;
            let p = scroll_pattern(&el)?;
            p.scroll(a, ScrollAmount::NoAmount)
                .map_err(|e| anyhow!("ScrollHorizontal failed: {e}"))?;
            "scrolled horizontally via UIA ScrollPattern".to_string()
        }
        "ScrollVertical" => {
            let a = scroll_amount(arg)?;
            let p = scroll_pattern(&el)?;
            p.scroll(ScrollAmount::NoAmount, a)
                .map_err(|e| anyhow!("ScrollVertical failed: {e}"))?;
            "scrolled vertically via UIA ScrollPattern".to_string()
        }
        "SetScrollPercent" => {
            let obj = object_arg(name, arg)?;
            let h = percent(obj.get("horizontalPercent"), "horizontalPercent")?;
            let v = percent(obj.get("verticalPercent"), "verticalPercent")?;
            let p = scroll_pattern(&el)?;
            p.set_scroll_percent(h, v)
                .map_err(|e| anyhow!("SetScrollPercent failed: {e}"))?;
            format!("scroll position set to {h},{v} via UIA ScrollPattern")
        }
        "Move" => {
            let obj = object_arg(name, arg)?;
            let x = finite(obj.get("x"), "x")?;
            let y = finite(obj.get("y"), "y")?;
            let p = transform_pattern(&el)?;
            p.move_to(x, y)
                .map_err(|e| anyhow!("Move failed: {e}"))?;
            format!("moved to ({x},{y}) via UIA TransformPattern")
        }
        "Resize" => {
            let obj = object_arg(name, arg)?;
            let w = positive(obj.get("width"), "width")?;
            let h = positive(obj.get("height"), "height")?;
            let p = transform_pattern(&el)?;
            p.resize(w, h)
                .map_err(|e| anyhow!("Resize failed: {e}"))?;
            format!("resized to {w}x{h} via UIA TransformPattern")
        }
        "Rotate" => {
            let deg = finite_arg(name, arg)?;
            let p = transform_pattern(&el)?;
            p.rotate(deg)
                .map_err(|e| anyhow!("Rotate failed: {e}"))?;
            format!("rotated {deg} degrees via UIA TransformPattern")
        }
        "Close" => {
            let p = el
                .get_pattern::<UIWindowPattern>()
                .map_err(|_| anyhow!("element does not support UIA WindowPattern"))?;
            p.close().map_err(|e| anyhow!("Close failed: {e}"))?;
            "closed via UIA WindowPattern".to_string()
        }
        "SetWindowVisualState" => {
            let state = match string_arg(name, arg)?.as_str() {
                "Normal" => WindowVisualState::Normal,
                "Maximized" => WindowVisualState::Maximized,
                "Minimized" => WindowVisualState::Minimized,
                other => bail!(
                    "SetWindowVisualState must be Normal, Maximized or Minimized, not '{other}'"
                ),
            };
            let p = el
                .get_pattern::<UIWindowPattern>()
                .map_err(|_| anyhow!("element does not support UIA WindowPattern"))?;
            p.set_window_visual_state(state)
                .map_err(|e| anyhow!("SetWindowVisualState failed: {e}"))?;
            format!("window visual state set to {:?}", state)
        }
        "SetDockPosition" => {
            let pos = match string_arg(name, arg)?.as_str() {
                "Top" => DockPosition::Top,
                "Left" => DockPosition::Left,
                "Bottom" => DockPosition::Bottom,
                "Right" => DockPosition::Right,
                "Fill" => DockPosition::Fill,
                "None" => DockPosition::None,
                other => bail!(
                    "SetDockPosition must be Top, Left, Bottom, Right, Fill or None, not '{other}'"
                ),
            };
            let p = el
                .get_pattern::<UIDockPattern>()
                .map_err(|_| anyhow!("element does not support UIA DockPattern"))?;
            p.set_dock_position(pos)
                .map_err(|e| anyhow!("SetDockPosition failed: {e}"))?;
            format!("dock position set to {:?}", pos)
        }
        "SetCurrentView" => {
            let view = match arg {
                Some(Value::Number(n)) => n
                    .as_i64()
                    .and_then(|v| i32::try_from(v).ok())
                    .ok_or_else(|| anyhow!("SetCurrentView requires a 32-bit integer viewId"))?,
                Some(_) => bail!("SetCurrentView requires a 32-bit integer viewId"),
                None => bail!("SetCurrentView requires an argument"),
            };
            let p = el
                .get_pattern::<UIMultipleViewPattern>()
                .map_err(|_| anyhow!("element does not support UIA MultipleViewPattern"))?;
            p.set_current_view(view)
                .map_err(|e| anyhow!("SetCurrentView failed: {e}"))?;
            format!("current view set to {view}")
        }
        "Realize" => crate::uia::realize(hwnd, rid)?,
        other => bail!("unknown action '{other}'"),
    };
    Ok(detail)
}

fn scroll_pattern(el: &uiautomation::UIElement) -> Result<UIScrollPattern> {
    el.get_pattern::<UIScrollPattern>()
        .map_err(|_| anyhow!("element does not support UIA ScrollPattern"))
}

fn transform_pattern(el: &uiautomation::UIElement) -> Result<UITransformPattern> {
    el.get_pattern::<UITransformPattern>()
        .map_err(|_| anyhow!("element does not support UIA TransformPattern"))
}

fn object_arg<'a>(name: &str, arg: Option<&'a Value>) -> Result<&'a Map<String, Value>> {
    match arg {
        Some(Value::Object(m)) => Ok(m),
        Some(_) => bail!("{name} requires an object argument"),
        None => bail!("{name} requires an object argument"),
    }
}

fn string_arg(name: &str, arg: Option<&Value>) -> Result<String> {
    match arg {
        Some(Value::String(s)) => Ok(s.clone()),
        Some(_) => bail!("{name} requires a string argument"),
        None => bail!("{name} requires a string argument"),
    }
}

fn finite_arg(name: &str, arg: Option<&Value>) -> Result<f64> {
    finite(arg, name)
}

fn finite(v: Option<&Value>, field: &str) -> Result<f64> {
    let n = match v {
        Some(Value::Number(n)) => n.as_f64(),
        Some(_) => bail!("{field} must be a finite number"),
        None => bail!("{field} is required"),
    };
    match n {
        Some(n) if n.is_finite() => Ok(n),
        _ => bail!("{field} must be a finite number"),
    }
}

fn positive(v: Option<&Value>, field: &str) -> Result<f64> {
    let n = finite(v, field)?;
    if n <= 0.0 {
        bail!("{field} must be positive");
    }
    Ok(n)
}

fn percent(v: Option<&Value>, field: &str) -> Result<f64> {
    let n = finite(v, field)?;
    if n != -1.0 && !(0.0..=100.0).contains(&n) {
        bail!("{field} must be 0..100 or -1 (NoScroll)");
    }
    Ok(n)
}

fn scroll_amount(v: Option<&Value>) -> Result<ScrollAmount> {
    match v {
        Some(Value::String(s)) => match s.as_str() {
            "LargeDecrement" => Ok(ScrollAmount::LargeDecrement),
            "SmallDecrement" => Ok(ScrollAmount::SmallDecrement),
            "NoAmount" => Ok(ScrollAmount::NoAmount),
            "LargeIncrement" => Ok(ScrollAmount::LargeIncrement),
            "SmallIncrement" => Ok(ScrollAmount::SmallIncrement),
            other => bail!(
                "scroll amount must be LargeDecrement, SmallDecrement, NoAmount, LargeIncrement or SmallIncrement, not '{other}'"
            ),
        },
        Some(_) => bail!("scroll amount must be a string enum value"),
        None => bail!("scroll amount is required"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_schema_has_the_fixed_outer_shape() {
        let s = schema("Invoke").unwrap();
        assert_eq!(s["type"], "object");
        assert_eq!(s["properties"]["argument"]["type"], "null");
        assert_eq!(s["required"].as_array().unwrap().len(), 0);
        assert_eq!(s["additionalProperties"], false);

        let s = schema("Move").unwrap();
        assert_eq!(s["properties"]["argument"]["required"], json!(["x", "y"]));
        assert_eq!(s["required"], json!(["argument"]));
    }

    #[test]
    fn every_advertised_name_has_a_schema() {
        for name in supported_names() {
            assert!(schema(name).is_ok(), "{name} has no schema");
        }
    }

    #[test]
    fn scroll_amount_names_are_exact() {
        assert!(scroll_amount(Some(&json!("LargeIncrement"))).is_ok());
        assert!(scroll_amount(Some(&json!("large_increment"))).is_err());
    }
}
