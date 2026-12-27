//! Always start at the shared HWND. ElementFromPoint would see the occluding
//! application. Cache a control view in one provider call and revalidate refs.
use crate::{
    desktop::{class, hwnd, Window},
    uid,
};
use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use windows::Win32::{
    Foundation::{HWND, POINT, RECT},
    System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER},
    UI::{Accessibility::*, WindowsAndMessaging::*},
};

struct Item {
    win: Window,
    document: bool,
    role: &'static str,
    name: String,
    bounds: RECT,
    enabled: bool,
    checked: Option<bool>,
    selected: Option<bool>,
    element: IUIAutomationElement,
}

#[allow(non_upper_case_globals)] // Windows SDK identifiers
fn role_for(control: UIA_CONTROLTYPE_ID) -> Option<&'static str> {
    Some(match control {
        UIA_ButtonControlTypeId => "AXButton",
        UIA_HyperlinkControlTypeId => "AXLink",
        UIA_CheckBoxControlTypeId => "AXCheckBox",
        UIA_RadioButtonControlTypeId => "AXRadioButton",
        UIA_EditControlTypeId => "AXTextField",
        UIA_ComboBoxControlTypeId => "AXComboBox",
        UIA_TabItemControlTypeId => "AXTab",
        UIA_MenuItemControlTypeId => "AXMenuItem",
        UIA_TextControlTypeId => "AXStaticText",
        // Chromium/Edge expose table values as DataItem, often with no
        // text child. These are evidence, not actionable references.
        UIA_DataItemControlTypeId => "AXCell",
        UIA_HeaderItemControlTypeId => "AXColumnHeader",
        UIA_ListItemControlTypeId => "AXRow",
        UIA_SliderControlTypeId => "AXSlider",
        UIA_DocumentControlTypeId => "AXDocument",
        UIA_ScrollBarControlTypeId => "AXScrollBar",
        UIA_ImageControlTypeId => "AXImage",
        _ => return None,
    })
}

enum Press {
    Invoke(IUIAutomationInvokePattern),
    Toggle(IUIAutomationTogglePattern),
    Select(IUIAutomationSelectionItemPattern),
}
impl Item {
    fn press(&self) -> Option<Press> {
        if !self.enabled {
            return None;
        }
        unsafe {
            match self.role {
                "AXButton" | "AXLink" | "AXMenuItem" => self
                    .element
                    .GetCurrentPatternAs(UIA_InvokePatternId)
                    .ok()
                    .map(Press::Invoke)
                    .or_else(|| {
                        (self.role != "AXLink")
                            .then(|| {
                                self.element
                                    .GetCurrentPatternAs(UIA_TogglePatternId)
                                    .ok()
                                    .map(Press::Toggle)
                                    .or_else(|| {
                                        (self.role == "AXButton")
                                            .then(|| {
                                                self.element
                                                    .GetCurrentPatternAs(UIA_SelectionItemPatternId)
                                                    .ok()
                                                    .map(Press::Select)
                                            })
                                            .flatten()
                                    })
                            })
                            .flatten()
                    }),
                "AXCheckBox" => self
                    .element
                    .GetCurrentPatternAs(UIA_TogglePatternId)
                    .ok()
                    .map(Press::Toggle),
                "AXRadioButton" | "AXTab" | "AXRow" => self
                    .element
                    .GetCurrentPatternAs(UIA_SelectionItemPatternId)
                    .ok()
                    .map(Press::Select),
                _ => None,
            }
        }
    }
    fn dispatch(&self, pattern: Press, check: &dyn Fn() -> Result<()>) -> Result<()> {
        self.win.check()?;
        unsafe {
            ensure!(
                self.element.CurrentBoundingRectangle()? == self.bounds
                    && self.element.CurrentName()? == self.name
                    && self.element.CurrentIsEnabled()?.as_bool()
                    && !self.element.CurrentIsOffscreen()?.as_bool(),
                "stale_ref"
            );
            if let (Press::Toggle(p), Some(expected)) = (&pattern, self.checked) {
                let wanted = if expected {
                    ToggleState_On
                } else {
                    ToggleState_Off
                };
                ensure!(p.CurrentToggleState()? == wanted, "stale_ref");
            }
            check()?;
            match pattern {
                Press::Invoke(p) => p.Invoke(),
                Press::Toggle(p) => p.Toggle(),
                Press::Select(p) => p.Select(),
            }
            .map_err(|_| anyhow::anyhow!("unknown"))?;
        }
        Ok(())
    }
}

pub struct Automation {
    api: IUIAutomation2,
    refs: HashMap<String, Item>,
}

impl Automation {
    pub fn new() -> Result<Self> {
        unsafe {
            let api: IUIAutomation2 =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            // Invoke and SetValue otherwise request focus before the action,
            // which can bring an occluded browser window to the foreground.
            api.SetAutoSetFocus(false)?;
            api.SetConnectionTimeout(800)?;
            api.SetTransactionTimeout(1200)?;
            Ok(Self {
                api,
                refs: HashMap::new(),
            })
        }
    }
    fn scan(&self, win: Window, document: bool) -> Result<Vec<Item>> {
        win.check()?;
        unsafe {
            let root = self.api.ElementFromHandle(hwnd(win.id))?;
            let cache = self.api.CreateCacheRequest()?;
            for prop in [
                UIA_NamePropertyId,
                UIA_ControlTypePropertyId,
                UIA_BoundingRectanglePropertyId,
                UIA_IsEnabledPropertyId,
                UIA_IsOffscreenPropertyId,
                UIA_ToggleToggleStatePropertyId,
                UIA_SelectionItemIsSelectedPropertyId,
                UIA_IsSelectionItemPatternAvailablePropertyId,
                UIA_ValueIsReadOnlyPropertyId,
            ] {
                cache.AddProperty(prop)?;
            }
            // Ask the provider for visible controls. Offscreen rows should
            // not change whether a visible control can be resolved.
            let visible = self.api.CreatePropertyCondition(
                UIA_IsOffscreenPropertyId,
                &windows::core::VARIANT::from(false),
            )?;
            let controls = self
                .api
                .CreateAndCondition(&self.api.ControlViewCondition()?, &visible)?;
            // Browser UI (e.g. a Translate pop-up) can overlap a document.
            // Bounds cannot tell which tree an accessible button belongs to.
            let nodes = if document {
                let kind = self.api.CreatePropertyCondition(
                    UIA_ControlTypePropertyId,
                    &windows::core::VARIANT::from(UIA_DocumentControlTypeId.0),
                )?;
                let query = self.api.CreateAndCondition(&kind, &visible)?;
                let doc = root
                    .FindFirst(TreeScope_Descendants, &query)
                    .map_err(|_| anyhow::anyhow!("document_unavailable"))?;
                doc.FindAllBuildCache(TreeScope_Subtree, &controls, &cache)?
            } else {
                root.FindAllBuildCache(TreeScope_Descendants, &controls, &cache)?
            };
            let n = nodes.Length()?;
            let mut items = Vec::new();
            for i in 0..n {
                let element = nodes.GetElement(i)?;
                if element.CachedIsOffscreen()?.as_bool() {
                    continue;
                }
                let Some(role) = role_for(element.CachedControlType()?) else {
                    continue;
                };
                let bounds = element.CachedBoundingRectangle()?;
                let name = element.CachedName()?.to_string();
                let enabled = element.CachedIsEnabled()?.as_bool();
                let checked = if role == "AXCheckBox" {
                    element
                        .GetCachedPropertyValueEx(UIA_ToggleToggleStatePropertyId, true)
                        .and_then(|v| i32::try_from(&v))
                        .ok()
                        .filter(|v| *v == ToggleState_Off.0 || *v == ToggleState_On.0)
                        .map(|v| v == ToggleState_On.0)
                } else {
                    None
                };
                let selected = if matches!(role, "AXRow" | "AXRadioButton" | "AXTab") {
                    element
                        .GetCachedPropertyValueEx(UIA_SelectionItemIsSelectedPropertyId, true)
                        .and_then(|v| bool::try_from(&v))
                        .ok()
                } else {
                    None
                };
                items.push(Item {
                    win,
                    document,
                    role,
                    name,
                    bounds,
                    enabled,
                    checked,
                    selected,
                    element,
                });
            }
            Ok(items)
        }
    }
    pub fn elements(&mut self, win: Window, document: bool) -> Result<Value> {
        let [l, t, ..] = win.bounds()?;
        // A page transition can retire part of a cached subtree mid-read.
        // Only retry this read. Never repeat an invocation, toggle or set.
        let mut scan = self.scan(win, document);
        for _ in 0..2 {
            if !scan
                .as_ref()
                .err()
                .and_then(|e| e.downcast_ref::<windows::core::Error>())
                .is_some_and(|e| e.code().0 as u32 == UIA_E_ELEMENTNOTAVAILABLE)
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
            scan = self.scan(win, document);
        }
        let items = scan?;
        // Keep an ID as long as the underlying live control is unchanged.
        // Index old candidates by position to avoid a quadratic COM scan.
        // Document-only reads must not evict window-level references.
        let mut old = HashMap::<_, Vec<_>>::new();
        for (key, item) in std::mem::take(&mut self.refs) {
            if item.win != win || item.document != document {
                self.refs.insert(key, item);
            } else {
                old.entry((item.bounds.left, item.bounds.top))
                    .or_default()
                    .push((key, item));
            }
        }
        let mut rows = Vec::new();
        for item in items {
            let b = item.bounds;
            let mut row = json!({"role":item.role,"name":item.name,"enabled":item.enabled,
                "bounds":[b.left-l,b.top-t,b.right-b.left,b.bottom-b.top]});
            if let Some(checked) = item.checked {
                row["checked"] = json!(checked);
            }
            if let Some(selected) = item.selected {
                row["selected"] = json!(selected);
            }
            // A list item may be just the container for a real link. Keep it
            // searchable and available for centering without advertising a
            // selection action the provider explicitly does not implement.
            if item.role == "AXRow" && item.selected.is_none() && unsafe {
                item.element
                    .GetCachedPropertyValueEx(UIA_IsSelectionItemPatternAvailablePropertyId, true)
                    .and_then(|v| bool::try_from(&v))
                    .ok() == Some(false)
            } {
                row["pressable"] = json!(false);
            }
            // Editable combo boxes (including autocomplete fields) can
            // expose Value directly instead of providing an Edit child.
            // A missing property must not turn a list into a text input.
            let editable_combo = item.role == "AXComboBox"
                && unsafe {
                    item.element
                        .GetCachedPropertyValueEx(UIA_ValueIsReadOnlyPropertyId, true)
                        .and_then(|v| bool::try_from(&v))
                        .ok()
                        == Some(false)
                };
            if item.enabled
                && (editable_combo
                    || matches!(
                        item.role,
                        "AXButton"
                            | "AXLink"
                            | "AXCheckBox"
                            | "AXRadioButton"
                            | "AXMenuItem"
                            | "AXTab"
                            | "AXRow"
                            | "AXTextField"
                    ))
            {
                let id = old
                    .get_mut(&(b.left, b.top))
                    .and_then(|bucket| {
                        let i = bucket.iter().position(|(_, prior)| {
                            item.role == prior.role
                                && item.name == prior.name
                                && item.bounds == prior.bounds
                                && item.checked == prior.checked
                                && item.selected == prior.selected
                                && unsafe {
                                    self.api
                                        .CompareElements(&item.element, &prior.element)
                                        .is_ok_and(|same| same.as_bool())
                                }
                        })?;
                        Some(bucket.swap_remove(i).0)
                    })
                    .unwrap_or_else(|| format!("@{}", uid()));
                row["ref"] = json!(id);
                self.refs.insert(id, item);
            }
            rows.push(row)
        }
        Ok(json!({"source":"uia","items":rows,"complete":true}))
    }
    fn resolve(&self, win: Window, id: &str) -> Result<Item> {
        let item = self
            .refs
            .get(id)
            .filter(|i| i.win == win)
            .context("stale_ref")?;
        let items = self.scan(win, item.document)?;
        let mut found = items.into_iter().filter(|i| {
            i.name == item.name
                && i.role == item.role
                && i.bounds == item.bounds
                && i.checked == item.checked
                && i.selected == item.selected
                && unsafe {
                    self.api
                        .CompareElements(&i.element, &item.element)
                        .is_ok_and(|b| b.as_bool())
                }
        });
        let current = found.next().context("stale_ref")?;
        ensure!(found.next().is_none(), "ambiguous_element");
        ensure!(current.enabled, "element_disabled");
        Ok(current)
    }
    pub fn set(
        &self,
        win: Window,
        id: &str,
        text: &str,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Option<bool>> {
        let current = self.resolve(win, id)?;
        ensure!(
            matches!(current.role, "AXTextField" | "AXComboBox"),
            "not_text_field"
        );
        unsafe {
            let field: IUIAutomationValuePattern = current
                .element
                .GetCurrentPatternAs(UIA_ValuePatternId)
                .map_err(|_| anyhow::anyhow!("value_pattern_unavailable"))?;
            ensure!(!field.CurrentIsReadOnly()?.as_bool(), "read_only");
            let expected = windows::core::BSTR::from(text);
            check()?;
            field
                .SetValue(&expected)
                .map_err(|_| anyhow::anyhow!("unknown"))?;
            // An unavailable password flag or value leaves dispatch unverified.
            if !current
                .element
                .CurrentIsPassword()
                .is_ok_and(|p| !p.as_bool())
            {
                return Ok(None);
            }
            // Chromium and other providers can expose the previous value for
            // a few frames. Retry only the read on the same element. A lost
            // provider after SetValue leaves the dispatch status intact.
            let mut value = field.CurrentValue();
            for delay_ms in [16, 32, 64] {
                match value {
                    Ok(ref actual) if actual == &expected => return Ok(Some(true)),
                    Err(_) => return Ok(None),
                    _ => {}
                }
                std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                if check().is_err() {
                    return Ok(None);
                }
                value = field.CurrentValue();
            }
            let Ok(actual) = value else { return Ok(None) };
            if actual == expected {
                return Ok(Some(true));
            }
            // ValuePattern may expose only a prefix of a long field. Confirm
            // through the same element's full text without writing again.
            // A real maxlength also yields a prefix, so require exact equality.
            if expected.as_wide().starts_with(actual.as_wide()) {
                let full = current.element
                    .GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                    .and_then(|pattern| pattern.DocumentRange())
                    .and_then(|range| range.GetText(-1));
                if full.is_ok_and(|text| text == expected) {
                    return Ok(Some(true));
                }
            }
            Ok(Some(false))
        }
    }
    pub fn press(&self, win: Window, id: &str, check: &dyn Fn() -> Result<()>) -> Result<()> {
        let current = self.resolve(win, id)?;
        current.dispatch(current.press().context("element_not_actionable")?, check)
    }
    // Ask the selected window's provider to show an item. A name match
    // outside the viewport is never a reference for clicking or editing.
    pub fn reveal(
        &self,
        win: Window,
        role: &str,
        name: &str,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        ensure!(!name.is_empty() && name.len() <= 2048, "invalid_name");
        unsafe {
            let root = self.api.ElementFromHandle(hwnd(win.id))?;
            let named = self
                .api
                .CreatePropertyCondition(UIA_NamePropertyId, &windows::core::VARIANT::from(name))?;
            let controls = self
                .api
                .CreateAndCondition(&self.api.ControlViewCondition()?, &named)?;
            let nodes = root.FindAll(TreeScope_Descendants, &controls)?;
            let n = nodes.Length()?;
            let mut target = None;
            for i in 0..n {
                let node = nodes.GetElement(i)?;
                if role_for(node.CurrentControlType()?) == Some(role) {
                    ensure!(target.is_none(), "ambiguous_element");
                    target = Some(node);
                }
            }
            let node = target.context("element_missing")?;
            ensure!(node.CurrentName()? == name, "stale_ref");
            if !node.CurrentIsOffscreen()?.as_bool() {
                return Ok(());
            }
            let Ok(scroll) =
                node.GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(UIA_ScrollItemPatternId)
            else {
                ensure!(role == "AXRow", "scroll_item_unavailable");
                let list = self.api.ControlViewWalker()?.GetParentElement(&node)?;
                let h = list.CurrentNativeWindowHandle()?;
                let kind = class(h).to_ascii_lowercase();
                ensure!(
                    (kind == "listbox" || kind.starts_with("windowsforms10.listbox."))
                        && IsChild(hwnd(win.id), h).as_bool(),
                    "scroll_item_unavailable"
                );
                let style = GetWindowLongW(h, GWL_STYLE);
                ensure!(
                    style & (LBS_OWNERDRAWFIXED | LBS_OWNERDRAWVARIABLE) == 0
                        || style & LBS_HASSTRINGS != 0,
                    "scroll_item_unavailable"
                );
                // Win32 ListBox exposes names even when ScrollItem is absent.
                // LB_SETTOPINDEX changes the viewport without selecting a row.
                let text: Vec<_> = name.encode_utf16().chain([0]).collect();
                let find = |after| {
                    crate::input::send_control(h, LB_FINDSTRINGEXACT, after, text.as_ptr() as isize)
                };
                let index = find(usize::MAX)?;
                ensure!((index as i32) >= 0, "element_missing");
                ensure!(find(index)? == index, "ambiguous_element");
                check()?;
                ensure!(IsChild(hwnd(win.id), h).as_bool(), "target_changed");
                ensure!(
                    crate::input::send_control(h, LB_SETTOPINDEX, index, 0)? == 0,
                    "scroll_failed"
                );
                return Ok(());
            };
            check()?;
            scroll
                .ScrollIntoView()
                .map_err(|_| anyhow::anyhow!("unknown"))?;
        }
        Ok(())
    }
    pub fn center(&self, win: Window, id: &str, check: &dyn Fn() -> Result<()>) -> Result<()> {
        let item = self.resolve(win, id)?;
        let b = item.bounds;
        ensure!(b.right > b.left && b.bottom > b.top, "invalid_bounds");
        let p = POINT {
            x: b.left.midpoint(b.right),
            y: b.top.midpoint(b.bottom),
        };
        self.scroll(win, p, None, &|| {
            ensure!(
                unsafe { item.element.CurrentBoundingRectangle()? } == b,
                "stale_ref"
            );
            check()
        })
    }
    // Some providers route WM_MOUSEWHEEL by screen position, even when the
    // HWND was explicit. An occluded point must stay inside the shared tree.
    pub fn scroll(
        &self,
        win: Window,
        p: POINT,
        delta: Option<i64>,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        win.check()?;
        unsafe {
            let root = self.api.ElementFromHandle(hwnd(win.id))?;
            let condition = self.api.CreatePropertyCondition(
                UIA_ScrollVerticallyScrollablePropertyId,
                &windows::core::VARIANT::from(true),
            )?;
            let nodes = root.FindAll(TreeScope_Subtree, &condition)?;
            let count = nodes.Length()?;
            let mut target = None;
            for i in 0..count {
                check()?;
                let node = nodes.GetElement(i)?;
                let b = node.CurrentBoundingRectangle()?;
                if b.left <= p.x
                    && p.x < b.right
                    && b.top <= p.y
                    && p.y < b.bottom
                    && !node.CurrentIsOffscreen()?.as_bool()
                {
                    ensure!(target.is_none(), "ambiguous_scroll_target");
                    target = Some((node, b));
                }
            }
            let (node, b) = target.context("occluded_scroll_target")?;
            let pattern: IUIAutomationScrollPattern =
                node.GetCurrentPatternAs(UIA_ScrollPatternId)?;
            let view = pattern.CurrentVerticalViewSize()?;
            let y = pattern.CurrentVerticalScrollPercent()?;
            ensure!(
                view > 0.0 && view < 100.0 && (0.0..=100.0).contains(&y),
                "invalid_scroll_range"
            );
            // Approximate one wheel notch as 100 physical pixels. UIA reports
            // view size as a fraction of the document, position of the travel.
            let travel = (b.bottom - b.top) as f64 * (100.0 - view) / view;
            let pixels = match delta {
                Some(wheel) => -(wheel as f64) * 100.0 / 120.0,
                None => (p.y - b.top.midpoint(b.bottom)) as f64,
            };
            let next = (y + pixels * 100.0 / travel).clamp(0.0, 100.0);
            if (next - y).abs() < f64::EPSILON {
                return Ok(());
            }
            let x = pattern.CurrentHorizontalScrollPercent()?;
            win.check()?;
            ensure!(
                node.CurrentBoundingRectangle()? == b
                    && node.CurrentIsEnabled()?.as_bool()
                    && !node.CurrentIsOffscreen()?.as_bool(),
                "stale_ref"
            );
            check()?;
            pattern
                .SetScrollPercent(x, next)
                .map_err(|_| anyhow::anyhow!("unknown"))?;
        }
        Ok(())
    }
    // Rich Edit's EM_CHARFROMPOS expects a pointer in the target process.
    // Resolve a degenerate range through the target HWND even when covered.
    pub fn place_caret(&self, h: HWND, p: POINT, word: bool, check: &dyn Fn() -> Result<()>) -> Result<()> {
        unsafe {
            let element = self.api.ElementFromHandle(h)?;
            let pattern: IUIAutomationTextPattern = element
                .GetCurrentPatternAs(UIA_TextPatternId)
                .context("no_actionable_control")?;
            let range = pattern.RangeFromPoint(p)?;
            if word {
                range.ExpandToEnclosingUnit(TextUnit_Word).context("double_click_unsupported")?;
            }
            check()?;
            range.Select().context("unknown")?;
        }
        Ok(())
    }
    pub fn click(&self, win: Window, p: POINT, check: &dyn Fn() -> Result<()>) -> Result<bool> {
        let items = self.scan(win, false)?;
        let hits = items.iter().filter(|i| {
            let b = i.bounds;
            b.left <= p.x
                && p.x < b.right
                && b.top <= p.y
                && p.y < b.bottom
        });
        // Prefer a control embedded in a row over selecting its parent row.
        let mut controls = hits.clone().filter(|i| matches!(i.role,
            "AXButton" | "AXLink" | "AXCheckBox" | "AXRadioButton" | "AXTab" | "AXMenuItem"
        ));
        let i = if let Some(control) = controls.next() {
            ensure!(controls.next().is_none(), "ambiguous_element");
            control
        } else {
            // Virtual editors require SetValue. Never select their containing row.
            if hits.clone().any(|i| matches!(i.role, "AXTextField" | "AXComboBox")) {
                return Ok(false);
            }
            let mut rows = hits.filter(|i| i.role == "AXRow");
            let Some(row) = rows.next() else { return Ok(false) };
            ensure!(rows.next().is_none(), "ambiguous_element");
            row
        };
        ensure!(i.enabled, "element_disabled");
        let Some(action) = i.press() else {
            return Ok(false);
        };
        i.dispatch(action, check)?;
        Ok(true)
    }
}
