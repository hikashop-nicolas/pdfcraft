use super::globals::{recalculate, relayout};
use super::host::{HNode, XHost, host};
use super::instances::{instance_manager, list_object};
use super::model::{MAX_DEPTH, XfaEffect, XfaKind};
use super::{
    Attribute, Context, JsObject, JsProxy, JsResult, JsString, JsValue, NativeFunction, ObjectInitializer, arg, as_number, clip, error, function,
    js_string, s, text,
};
use super::{choice, props};

// ── node objects ────────────────────────────────────────────────────────────────────────────

const IDX: &str = "__xfaNode";

pub(super) fn node_index(target: &JsValue, ctx: &mut Context) -> JsResult<usize> {
    let o = target.as_object().ok_or_else(|| error("not an XFA node"))?;
    let v = o.get(JsString::from(IDX), ctx)?;
    let n = v.to_number(ctx)?;
    if !n.is_finite() || n < 0.0 {
        return Err(error("not an XFA node"));
    }
    Ok(n as usize)
}

/// A Proxy standing for node `idx`.
pub(super) fn node_object(ctx: &mut Context, idx: usize) -> JsResult<JsValue> {
    let target = ObjectInitializer::new(ctx).property(JsString::from(IDX), JsValue::from(idx as f64), Attribute::READONLY).build();
    let proxy = JsProxy::builder(target).get(node_get).set(node_set).has(node_has).build(ctx)?;
    Ok(proxy.into())
}

/// An object that takes any property read or write without complaint (`this.border.fill…`,
/// `this.fillColor = …`): what a script sets there changes nothing here. It is an object to `typeof`, as the node it
/// stands for would be, and the node methods read on it (`resolveNode`, `createNode`, …) are functions giving another one.
pub(super) fn sink(ctx: &mut Context) -> JsResult<JsValue> {
    let target = ObjectInitializer::new(ctx).build();
    let proxy = JsProxy::builder(target).get(sink_get).set(sink_set).build(ctx)?;
    Ok(proxy.into())
}

/// A stand-in that reads as `content` (`String(Text1.value)`), for a draw's `<value>`.
pub(super) fn sink_reading(ctx: &mut Context, content: &str) -> JsResult<JsValue> {
    let target = ObjectInitializer::new(ctx).property(JsString::from(SINK_TEXT), s(content), Attribute::READONLY).build();
    let proxy = JsProxy::builder(target).get(sink_get).set(sink_set).build(ctx)?;
    Ok(proxy.into())
}

const SINK_TEXT: &str = "__xfaText";

/// The node, list and model methods (XFA 3.3) a script may call on a stand-in.
const SINK_METHODS: &[&str] = &[
    "resolveNode",
    "resolveNodes",
    "createNode",
    "loadXML",
    "saveXML",
    "saveFilteredXML",
    "applyXSL",
    "assignNode",
    "clone",
    "getAttribute",
    "setAttribute",
    "getElement",
    "setElement",
    "isPropertySpecified",
    "append",
    "insert",
    "remove",
    "item",
    "namedItem",
];

/// A method giving a stand-in (`xfa.datasets.createNode(…)`, `ui.resolveNode("#text")`).
pub(super) fn sink_apply(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    sink(ctx)
}

fn sink_get(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let key = arg(args, 1);
    if key.as_symbol().is_some() {
        return Ok(JsValue::undefined());
    }
    let key = text(&key, ctx)?;
    if SINK_METHODS.contains(&key.as_str()) {
        return Ok(function(ctx, NativeFunction::from_fn_ptr(sink_apply)).into());
    }
    match key.as_str() {
        // `Text1.value.text.value` reads the draw's text, as `String(Text1.value)` does
        "text" | "exData" if reads_as_text(&arg(args, 0), ctx)? => {
            let content = sink_content(&arg(args, 0), ctx)?;
            sink_reading(ctx, &content)
        }
        "value" => Ok(s(&sink_content(&arg(args, 0), ctx)?)),
        "toString" | "valueOf" => {
            let content = sink_content(&arg(args, 0), ctx)?;
            Ok(function(ctx, NativeFunction::from_copy_closure_with_captures(sink_text, s(&content))).into())
        }
        // a draw's value is a node, which has no length, even when empty; any other stand-in may be a list
        // (`xfa.datasets.nodes`), and is an empty one
        "length" if reads_as_text(&arg(args, 0), ctx)? => Ok(JsValue::undefined()),
        "length" => Ok(JsValue::from(0)),
        _ => sink(ctx),
    }
}

/// Whether the stand-in on `target` is a draw's value (made by `sink_reading`).
fn reads_as_text(target: &JsValue, ctx: &mut Context) -> JsResult<bool> {
    let Some(o) = target.as_object() else { return Ok(false) };
    o.has_own_property(JsString::from(SINK_TEXT), ctx)
}

/// What the stand-in on `target` reads as.
fn sink_content(target: &JsValue, ctx: &mut Context) -> JsResult<String> {
    let Some(o) = target.as_object() else { return Ok(String::new()) };
    if !o.has_own_property(JsString::from(SINK_TEXT), ctx)? {
        return Ok(String::new());
    }
    let v = o.get(JsString::from(SINK_TEXT), ctx)?;
    text(&v, ctx)
}

fn sink_text(_: &JsValue, _: &[JsValue], content: &JsValue, _: &mut Context) -> JsResult<JsValue> {
    Ok(content.clone())
}

fn sink_set(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::from(true))
}

fn node_has(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::from(true))
}

fn value_js(h: &HNode) -> JsValue {
    if h.value.is_empty() {
        return JsValue::null();
    }
    if h.numeric
        && let Some(n) = as_number(&h.value)
    {
        return JsValue::from(n);
    }
    s(&h.value)
}

/// Whether node `i` adds no segment to SOM expressions: an unnamed subform or area, whose
/// content is its parent's there ("Transparent Nodes", XFA 3.3 pp. 94-95).
pub(crate) fn transparent(h: &XHost, i: usize) -> bool {
    h.nodes.get(i).is_some_and(|n| matches!(n.kind, XfaKind::Subform | XfaKind::Area)) && !h.owns_som(i)
}

/// The container whose SOM scope node `i` is in when `i` is a container itself: `i`, or its
/// nearest ancestor that is not an unnamed subform or area.
pub(crate) fn scope_of(h: &XHost, i: usize) -> usize {
    let mut at = i;
    for _ in 0..MAX_DEPTH {
        match h.nodes.get(at).and_then(|n| n.parent) {
            Some(p) if transparent(h, at) => at = p,
            _ => break,
        }
    }
    at
}

/// Visit the live objects named `name` in the SOM scope of `parent`, in document order, until
/// `visit` says to stop (`true`, which is then returned): the children of `parent`, and those
/// of its unnamed subforms and areas, which a SOM expression sees through (XFA 3.3 pp. 94-95,
/// Example 3.12: `Receipt.Description[1]` is in the second unnamed subform of `Receipt`).
fn scope_walk(h: &XHost, parent: usize, name: &str, depth: usize, visit: &mut dyn FnMut(usize) -> bool) -> bool {
    let Some(p) = h.nodes.get(parent).filter(|_| depth <= MAX_DEPTH) else { return false };
    for &c in p.children.iter() {
        let Some(n) = h.nodes.get(c).filter(|n| !n.gone) else { continue };
        if &*n.name == name {
            if visit(c) {
                return true;
            }
        } else if transparent(h, c) && scope_walk(h, c, name, depth + 1, visit) {
            return true;
        }
    }
    false
}

/// The first live object named `name` in the SOM scope of `parent` (see [`scoped`]).
pub(crate) fn child_named(h: &XHost, parent: usize, name: &str) -> Option<usize> {
    let mut first = None;
    scope_walk(h, parent, name, 0, &mut |c| {
        first = Some(c);
        true
    });
    first
}

/// The object whose instance manager `parent._name` is: the first repeating subform named
/// `name` in the SOM scope of `parent`, and with none the first object of the name. A subform
/// that occurs once before the repeating one of its name (a header row named as the rows are)
/// has no instances to manage.
pub(crate) fn managed_named(h: &XHost, parent: usize, name: &str) -> Option<usize> {
    let (mut first, mut repeating) = (None, None);
    scope_walk(h, parent, name, 0, &mut |c| {
        first.get_or_insert(c);
        let repeats = h.nodes.get(c).is_some_and(|n| n.repeatable);
        if repeats {
            repeating = Some(c);
        }
        repeats
    });
    repeating.or(first)
}

/// Every live object named `name` in the SOM scope of `parent`, in document order: what
/// `parent.name[*]` names, and `parent.name[n]` the one at place `n`.
pub(crate) fn scoped(h: &XHost, parent: usize, name: &str) -> Vec<usize> {
    let mut out = Vec::new();
    scope_walk(h, parent, name, 0, &mut |c| {
        out.push(c);
        false
    });
    out
}

/// The children of `parent` as SOM expressions see them: its own, with the content of each
/// unnamed subform or area in its place (gone ones included, as in its child list).
pub(crate) fn scope_members(h: &XHost, parent: usize) -> Vec<usize> {
    fn walk(h: &XHost, parent: usize, depth: usize, out: &mut Vec<usize>) {
        let Some(p) = h.nodes.get(parent).filter(|_| depth <= MAX_DEPTH) else { return };
        for &c in p.children.iter() {
            if transparent(h, c) {
                walk(h, c, depth + 1, out);
            } else {
                out.push(c);
            }
        }
    }
    let mut out = Vec::new();
    walk(h, parent, 0, &mut out);
    out
}

/// Every live instance named `name` among the children of `parent` itself, in order: what an
/// instance manager counts, adds to and removes from. A subform that occurs once is no instance
/// of a repeating one of its name (a header row named as the rows after it are): where one of
/// the name repeats, the instances are those that do.
pub(crate) fn instances(h: &XHost, parent: usize, name: &str) -> Vec<usize> {
    let named: Vec<usize> = h
        .nodes
        .get(parent)
        .map(|p| p.children.iter().copied().filter(|&c| h.nodes.get(c).is_some_and(|n| !n.gone && &*n.name == name)).collect())
        .unwrap_or_default();
    let repeats = |c: &usize| h.nodes.get(*c).is_some_and(|n| n.repeatable);
    if named.iter().any(repeats) { named.into_iter().filter(repeats).collect() } else { named }
}

/// The place of node `i` among the instances its instance manager counts (`instanceIndex`). The
/// number in its SOM path (`index`) is that only when no same-named object comes before the
/// first instance in its SOM scope.
pub(crate) fn instance_place(h: &XHost, i: usize) -> usize {
    let Some(n) = h.nodes.get(i) else { return 0 };
    n.parent.and_then(|p| instances(h, p, &n.name).iter().position(|&k| k == i)).unwrap_or(n.index)
}

/// Split a SOM string at periods that separate steps. Keep `\.` in a segment's spelling
/// until it is matched against a node's name, so joining segments preserves the expression.
/// The node-name reader also stops at the start of an index.
pub(super) fn som_segments(expr: &str, split_indexes: bool) -> impl Iterator<Item = &str> {
    let mut backslash = false;
    expr.split(move |c| {
        let separator = (split_indexes && c == '[') || (c == '.' && !backslash);
        backslash = c == '\\';
        separator
    })
}

/// The first live subform child of node `parent` named `name`, without collecting the others as [`instances`] does;
/// a field of that name before it is passed over.
fn first_subform(h: &XHost, parent: usize, name: &str) -> Option<usize> {
    h.nodes.get(parent)?.children.iter().copied().find(|&c| h.nodes.get(c).is_some_and(|n| !n.gone && &*n.name == name && n.kind == XfaKind::Subform))
}

/// Resolve a SOM expression from node `from`: `$`, `$form`, `$record`, `$host`, `xfa.form…`,
/// `parent`, `..name` (descendant search), `name[n]`, `name[*]`, `_name`. A name is looked for
/// in the SOM scope of the node before it ([`scoped`]), so through unnamed subforms and areas.
pub(crate) fn resolve_som(h: &XHost, from: usize, expr: &str) -> Vec<usize> {
    let expr = expr.trim();
    if expr.is_empty() {
        return vec![from];
    }
    let root = 0usize;
    let mut cur: Vec<usize> = vec![from];
    let mut rest = expr;
    let starts =
        [("$form", root), ("xfa.form", root), ("$record", root), ("xfa.datasets.data", root), ("xfa.record", root), ("$", from), ("this", from)];
    for (prefix, at) in starts {
        if let Some(r) = rest.strip_prefix(prefix)
            && (r.is_empty() || r.starts_with('.') || r.starts_with('['))
        {
            cur = vec![at];
            rest = r;
            break;
        }
    }
    let mut depth = 0;
    while !rest.is_empty() && depth < MAX_DEPTH {
        depth += 1;
        let descend = rest.starts_with("..");
        rest = rest.trim_start_matches('.');
        let end = som_segments(rest, true).next().map_or(rest.len(), str::len);
        let (name, after) = rest.split_at(end);
        let name = name.trim();
        let unescaped;
        let name = if name.contains(r"\.") {
            unescaped = name.replace(r"\.", ".");
            unescaped.as_str()
        } else {
            name
        };
        let (index, after) = match after.strip_prefix('[') {
            Some(a) => {
                let close = a.find(']').unwrap_or(a.len());
                let idx = a.get(..close).map(str::trim).unwrap_or("");
                (Some(idx.to_string()), a.get(close + 1..).unwrap_or(""))
            }
            None => (None, after),
        };
        rest = after;
        let mut next = Vec::new();
        for &c in &cur {
            match name {
                "" => {}
                "parent" => {
                    if let Some(p) = h.nodes.get(c).and_then(|n| n.parent) {
                        next.push(p);
                    }
                }
                // `#subform`, `#field[1]`: the node's own children of that class, named or not (XFA 3.3 p. 96)
                _ if !descend && name.strip_prefix('#').is_some_and(is_node_class) => {
                    let class = name.trim_start_matches('#');
                    // Like a name, a relative class a node has no child of is looked for among
                    // its siblings and in each enclosing container, nearest first.
                    let mut at = Some(c);
                    let mut guard = 0;
                    while let Some(p) = at
                        && depth == 1
                        && class_children(h, p, class).next().is_none()
                        && guard < MAX_DEPTH
                    {
                        at = h.nodes.get(p).and_then(|n| n.parent);
                        guard += 1;
                    }
                    if let Some(p) = at {
                        match index.as_deref() {
                            Some("*") => next.extend(class_children(h, p, class)),
                            Some(i) => next.extend(i.parse::<usize>().ok().and_then(|i| class_children(h, p, class).nth(i))),
                            None => next.extend(class_children(h, p, class).next()),
                        }
                    }
                }
                _ => {
                    // A numbered name asked of an unnamed subform or area is counted in the
                    // scope it belongs to (pp. 94-95): `yes[1]` from the first unnamed subform
                    // is the `yes` its neighbour holds. A name without a number stays local.
                    let at = if depth == 1 && !descend && index.is_some() { scope_of(h, c) } else { c };
                    let mut found: Vec<usize> = if descend { descendant_instances(h, c, name, 0) } else { scoped(h, at, name) };
                    // A relative name a node has no child for is looked for among its siblings
                    // and in each enclosing container, nearest first (so a field's script can
                    // say `resolveNode("otherField")`).
                    if found.is_empty() && depth == 1 && !descend {
                        let mut at = h.nodes.get(c).and_then(|n| n.parent);
                        let mut guard = 0;
                        while let Some(p) = at
                            && guard < MAX_DEPTH
                        {
                            // An unnamed subform's or area's content is its container's
                            // (pp. 94-95): a numbered name (`name[n]`, `name[*]`) is counted
                            // among all of that scope. A name without a number is the nearest
                            // one, as a bare name in a script is: the one in the unnamed
                            // subform the script's object is in comes before its neighbours'.
                            let p = if index.is_some() { scope_of(h, p) } else { p };
                            found = scoped(h, p, name);
                            if !found.is_empty() {
                                break;
                            }
                            at = h.nodes.get(p).and_then(|n| n.parent);
                            guard += 1;
                        }
                    }
                    match index.as_deref() {
                        Some("*") => next.extend(found),
                        Some(i) => {
                            // In a scope a number is the object's SOM number (pp. 94-95), which
                            // an unnamed object of the class shares with a named one (it doesn't
                            // advance the named ones' numbers), so it isn't the place among the
                            // matches once an unnamed subform's content is among them.
                            // Descendants (`..`) are numbered in their own containers, so there
                            // it stays the place.
                            let pick = i.parse::<usize>().ok().and_then(|i| {
                                if descend {
                                    found.get(i).copied()
                                } else {
                                    found.iter().copied().find(|&k| h.nodes.get(k).is_some_and(|n| n.index == i))
                                }
                            });
                            next.extend(pick);
                        }
                        None => next.extend(found.first()),
                    }
                }
            }
        }
        // Each node once: `row[*].parent.row[*]` would otherwise multiply the list by the
        // number of rows at every step.
        let mut seen = std::collections::HashSet::with_capacity(next.len());
        next.retain(|i| seen.insert(*i));
        cur = next;
        if cur.is_empty() {
            break;
        }
    }
    cur
}

/// The sibling instances of the first matching live descendant, in document order.
fn descendant_instances(h: &XHost, from: usize, name: &str, depth: usize) -> Vec<usize> {
    if depth > MAX_DEPTH {
        return Vec::new();
    }
    let Some(parent) = h.nodes.get(from) else { return Vec::new() };
    for &child in parent.children.iter() {
        if let Some(node) = h.nodes.get(child)
            && !node.gone
        {
            if &*node.name == name {
                return instances(h, from, name);
            }
            let found = descendant_instances(h, child, name, depth + 1);
            if !found.is_empty() {
                return found;
            }
        }
    }
    Vec::new()
}

/// The live children of node `parent` of class `class`, in order.
fn class_children<'a>(h: &'a XHost, parent: usize, class: &'a str) -> impl Iterator<Item = usize> + 'a {
    h.nodes
        .get(parent)
        .into_iter()
        .flat_map(|n| n.children.iter().copied())
        .filter(move |&k| h.nodes.get(k).is_some_and(|k| !k.gone && k.kind.class_name() == class))
}

/// Whether `class` names a class of the live form's nodes, which `#class` selects by.
fn is_node_class(class: &str) -> bool {
    matches!(class, "subform" | "field" | "exclGroup" | "draw" | "area")
}

/// The live descendants of node `from` named `name` (`from..name` in a SOM path), in document
/// order, to [`MAX_DEPTH`].
pub(crate) fn descendants_named(h: &XHost, from: usize, name: &str, depth: usize) -> Vec<usize> {
    let mut out = Vec::new();
    if depth > MAX_DEPTH {
        return out;
    }
    let Some(n) = h.nodes.get(from) else { return out };
    for &c in n.children.iter() {
        if let Some(k) = h.nodes.get(c)
            && !k.gone
        {
            if &*k.name == name {
                out.push(c);
            } else {
                out.extend(descendants_named(h, c, name, depth + 1));
            }
        }
    }
    out
}

/// A property read on a form node's Proxy: its value (and `formattedValue` as its picture shows
/// it), attributes, relatives, methods, instance managers and children by name.
fn node_get(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let idx = node_index(&arg(args, 0), ctx)?;
    let key = arg(args, 1);
    if key.as_symbol().is_some() {
        return Ok(JsValue::undefined());
    }
    let key = text(&key, ctx)?;
    // `.#name`: the attribute itself, whatever the children are called (XFA 3.3 p. 99)
    let (key, attribute) = match key.strip_prefix('#').filter(|k| SHADOWED_ATTRIBUTES.contains(k)) {
        Some(k) => (k.to_string(), true),
        None => (key, false),
    };
    let snapshot = {
        let h = host(ctx)?.borrow();
        let Some(n) = h.nodes.get(idx) else { return Ok(JsValue::undefined()) };
        (n.name.clone(), n.som.clone(), n.kind, n.value.clone(), n.presence.clone(), n.access.clone(), n.index, n.parent, n.children.clone())
    };
    let (name, som, kind, value, presence, access, index, parent, children) = snapshot;
    // A child named like an attribute, or like one of the members read from the properties, comes first (XFA 3.3 p. 99:
    // `Detail.name` is the field named `name`).
    let shadows = !attribute && (props::NODE_MEMBERS.contains(&key.as_str()) || SHADOWED_ATTRIBUTES.contains(&key.as_str()));
    let shadowing = if shadows { child_named(&host(ctx)?.borrow(), idx, &key) } else { None };
    if let Some(c) = shadowing {
        return node_object(ctx, c);
    }
    // A script object the subform declares comes first too, as a named child does (`form1.value` when it declares `value`).
    if key != IDX && !host(ctx)?.borrow().objects.is_empty() {
        let declared = super::objects::child_object(ctx, idx, &key)?;
        if !declared.is_undefined() {
            return Ok(declared);
        }
    }
    // `subform.variables.calcs`, unless a child of that name comes first
    if key == "variables" && kind == super::model::XfaKind::Subform && child_named(&host(ctx)?.borrow(), idx, &key).is_none() {
        return variables_object(ctx, idx);
    }
    Ok(match key.as_str() {
        IDX => JsValue::from(idx as f64),
        // on a draw, `value` is its <value> element (`Rectangle3.value.rectangle.fill…`), reading as the draw's text
        "value" if kind == XfaKind::Draw => sink_reading(ctx, &value)?,
        "rawValue" | "value" => host(ctx)?.borrow().nodes.get(idx).map_or(JsValue::null(), value_js),
        "formattedValue" => s(&host(ctx)?.borrow().nodes.get(idx).and_then(|n| n.formatted.as_deref().map(str::to_string)).unwrap_or(value)),
        "name" => s(&name),
        "somExpression" => s(&som),
        "className" => s(kind.class_name()),
        "index" => JsValue::from(index as f64),
        "instanceIndex" => JsValue::from(instance_place(&host(ctx)?.borrow(), idx) as f64),
        "presence" => s(&presence),
        "access" => s(&access),
        "isNull" => JsValue::from(value.is_empty()),
        "mandatory" => s(&props::node_mandatory(&host(ctx)?.borrow(), idx)),
        "fillColor" | "fontColor" | "borderColor" => {
            let path = props::shorthand_color(&key).unwrap_or_default();
            s(&props::node_color(&host(ctx)?.borrow(), idx, path))
        }
        "validationMessage" | "formatMessage" | "mandatoryMessage" => {
            let test = props::message_test(&key).unwrap_or_default();
            s(&props::node_message(&host(ctx)?.borrow(), idx, test))
        }
        "parent" => match parent {
            Some(p) => node_object(ctx, p)?,
            None => JsValue::null(),
        },
        "nodes" => {
            let live: Vec<usize> = {
                let h = host(ctx)?.borrow();
                children.iter().copied().filter(|&c| h.nodes.get(c).is_some_and(|n| !n.gone)).collect()
            };
            list_object(ctx, &live)?
        }
        "all" => {
            let live = match parent {
                Some(p) => {
                    let h = host(ctx)?.borrow();
                    scoped(&h, scope_of(&h, p), &name)
                }
                None => vec![idx],
            };
            list_object(ctx, &live)?
        }
        "instanceManager" => match parent {
            Some(p) => instance_manager(ctx, p, &name)?,
            None => JsValue::undefined(),
        },
        "resolveNode" => resolver(ctx, idx, false)?,
        "resolveNodes" => resolver(ctx, idx, true)?,
        "recalculate" => function(ctx, NativeFunction::from_fn_ptr(recalculate)).into(),
        "remerge" => function(ctx, NativeFunction::from_fn_ptr(relayout)).into(),
        "getAttribute" => node_method(ctx, idx, props::get_attribute),
        "getElement" => node_method(ctx, idx, props::get_element),
        "isPropertySpecified" => node_method(ctx, idx, props::is_property_specified),
        "createNode" => function(ctx, NativeFunction::from_fn_ptr(sink_apply)).into(),
        "setAttribute" | "execEvent" | "execInitialize" | "execCalculate" | "execValidate" | "setElement" | "loadXML" | "saveXML" | "clone" => {
            function(ctx, NativeFunction::from_fn_ptr(noop)).into()
        }
        "setItemState" => function(ctx, NativeFunction::from_fn_ptr(noop)).into(),
        "getItemState" => function(ctx, NativeFunction::from_fn_ptr(false_value)).into(),
        "getDeltas" => function(ctx, NativeFunction::from_fn_ptr(empty_list)).into(),
        "toString" | "valueOf" | "toJSON" => function(ctx, NativeFunction::from_fn_ptr(node_to_string)).into(),
        // a choice list's entries
        "length" => choice::length(&host(ctx)?.borrow(), idx).map_or(JsValue::undefined(), |n| JsValue::from(n as f64)),
        "selectedIndex" if choice::selected_index(&mut host(ctx)?.borrow_mut(), idx).is_some() => {
            JsValue::from(choice::selected_index(&mut host(ctx)?.borrow_mut(), idx).unwrap_or(-1) as f64)
        }
        "clearItems" => node_method(ctx, idx, choice::clear_items),
        "addItem" => node_method(ctx, idx, choice::add_item),
        "deleteItem" => node_method(ctx, idx, choice::delete_item),
        "setItems" => node_method(ctx, idx, choice::set_items),
        "boundItem" => node_method(ctx, idx, choice::bound_item),
        "getDisplayItem" => node_method(ctx, idx, choice::get_display_item),
        "getSaveItem" => node_method(ctx, idx, choice::get_save_item),
        other => {
            if let Some(child) = other.strip_prefix('_') {
                // The manager is that of the container the subform is a child of, which is an
                // unnamed subform of this one when the name was found through it.
                let owner = {
                    let h = host(ctx)?.borrow();
                    managed_named(&h, idx, child).map(|c| h.nodes.get(c).and_then(|n| n.parent).unwrap_or(idx))
                };
                return match owner {
                    Some(p) => instance_manager(ctx, p, child),
                    None => Ok(JsValue::undefined()),
                };
            }
            // `#border`: the property, whatever the children are called.
            if let Some(prop) = other.strip_prefix('#').filter(|p| props::NODE_PROPS.contains(p)) {
                return props::prop_object(ctx, idx, &props::node_prop_path(prop));
            }
            let found = child_named(&host(ctx)?.borrow(), idx, other);
            match found {
                Some(c) => node_object(ctx, c)?,
                // A child of the name comes first, for every name below: "XFA SOM resolves the
                // name clash in favor of the explicit naming" (XFA 3.3 p. 99).
                // Property objects (p. 78): read with the spec's defaults, written for this run
                // only.
                None if props::NODE_PROPS.contains(&other) => props::prop_object(ctx, idx, &props::node_prop_path(other))?,
                // Members not modelled yet take any read or write without complaint.
                // a script object the subform declares (`form1.calcs.sumFields()`, XFA 3.3 chapter 3), before a member the host
                // only stands in for (an object called `layout`)
                None => match super::objects::child_object(ctx, idx, other)? {
                    v if !v.is_undefined() => v,
                    _ if SINK_MEMBERS.contains(&other) => sink(ctx)?,
                    _ => document_property(ctx, other)?.unwrap_or_else(JsValue::undefined),
                },
            }
        }
    })
}

fn node_set(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let idx = node_index(&arg(args, 0), ctx)?;
    let key = arg(args, 1);
    if key.as_symbol().is_some() {
        return Ok(JsValue::from(true));
    }
    let key = text(&key, ctx)?;
    let raw = arg(args, 2);
    if key == "selectedIndex" {
        // a choice list's selection; on any other node the write is taken as before
        let i = raw.to_number(ctx)?;
        if choice::set_selected_index(&mut host(ctx)?.borrow_mut(), idx, i) {
            return Ok(JsValue::from(true));
        }
    }
    let value = if raw.is_null() || raw.is_undefined() { String::new() } else { text(&raw, ctx)? };
    let mut h = host(ctx)?.borrow_mut();
    let Some(n) = h.nodes.get(idx) else { return Ok(JsValue::from(true)) };
    let som = n.som.to_string();
    match key.as_str() {
        "rawValue" | "value" | "formattedValue" => {
            // Not a field: the property doesn't exist, as in Acrobat, and nothing is recorded.
            h.set_value(idx, value);
        }
        "presence" => {
            let p = match value.as_str() {
                "hidden" | "invisible" | "inactive" | "visible" => value.clone(),
                _ => return Ok(JsValue::from(true)),
            };
            h.set_state(idx, XfaEffect::SetPresence { som, presence: p });
        }
        "access" => {
            let a = match value.as_str() {
                "open" | "readOnly" | "protected" | "nonInteractive" => value.clone(),
                _ => return Ok(JsValue::from(true)),
            };
            h.set_state(idx, XfaEffect::SetAccess { som, access: a });
        }
        // a size or position the layout then takes
        "x" | "y" | "w" | "h" | "minH" | "maxH" | "minW" | "maxW" if is_measurement(&value) && child_named(&h, idx, &key).is_none() => {
            h.set_state(idx, XfaEffect::SetGeometry { som, prop: key.clone(), value: value.trim().to_string() });
        }
        // A child of the same name is what a read of the member gives (see `node_get`), so a
        // write names that child too, and doesn't reach the property; writes to a child by name
        // are not modelled, as for every other child name.
        k if props::NODE_MEMBERS.contains(&k) && child_named(&h, idx, k).is_some() => {}
        "mandatory" | "validationMessage" | "formatMessage" | "mandatoryMessage" => h.set_validation(idx, &key, clip(value)),
        "fillColor" | "fontColor" | "borderColor" => h.set_color(idx, &key, clip(value)),
        _ => {}
    }
    Ok(JsValue::from(true))
}

fn node_to_string(this: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let idx = node_index(this, ctx)?;
    Ok(s(&host(ctx)?.borrow().nodes.get(idx).map(|n| n.value.clone()).unwrap_or_default()))
}

/// A container's attributes a script reads as members, which a child of the same name takes over (XFA 3.3 p. 99).
const SHADOWED_ATTRIBUTES: &[&str] =
    &["name", "x", "y", "w", "h", "minH", "maxH", "minW", "maxW", "presence", "access", "relevant", "locale", "layout", "colSpan"];

/// Node members not modelled yet: a read gives an object that takes any read or write
/// ([`sink`]) unless a child has the name.
const SINK_MEMBERS: &[&str] = &[
    "h",
    "w",
    "x",
    "y",
    "minH",
    "maxH",
    "minW",
    "maxW",
    "layout",
    "model",
    "oneOfChild",
    "locale",
    "relevant",
    "colSpan",
    "dataNode",
    "defaultValue",
    "editValue",
    "selectedIndex",
    "event",
    "traversal",
];

/// The node method `f` bound to node `idx`.
fn node_method(ctx: &mut Context, idx: usize, f: fn(&JsValue, &[JsValue], &JsObject, &mut Context) -> JsResult<JsValue>) -> JsValue {
    let r = props::node_ref(ctx, idx);
    function(ctx, NativeFunction::from_copy_closure_with_captures(f, r)).into()
}

fn false_value(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::from(false))
}

pub(super) fn null_value(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::null())
}

/// A list with nothing in it: the deltas, the page content, the nodes of a dataset the host doesn't keep.
pub(super) fn empty_list(_: &JsValue, _: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    list_object(ctx, &[])
}

pub(super) fn noop(_: &JsValue, _: &[JsValue], _: &mut Context) -> JsResult<JsValue> {
    Ok(JsValue::undefined())
}

/// SOM expression `expr` split before its last step: the steps above it (`None` for a single step), the last step, and
/// whether that step searches descendants (`a..b`). A dot inside an index (`[...]`) does not split.
fn last_step(expr: &str) -> (Option<&str>, &str, bool) {
    let mut depth = 0usize;
    let mut cut = None;
    for (i, c) in expr.char_indices() {
        match c {
            '[' => depth += 1,
            ']' => depth = depth.saturating_sub(1),
            '.' if depth == 0 => cut = Some(i),
            _ => {}
        }
    }
    let Some(i) = cut else { return (None, expr, false) };
    let (above, last) = (expr.get(..i).unwrap_or(""), expr.get(i + 1..).unwrap_or(""));
    match above.strip_suffix('.') {
        Some(a) => (Some(a), last, true),
        None => (Some(above), last, false),
    }
}

/// The subform name in the last step of `_row` or `_row[0]`: a manager is one object, so `[0]` (the omitted index) is the
/// only index that reaches it; any other index, `[*]` included, reaches nothing.
fn manager_name(step: &str) -> Option<&str> {
    let name = match step.split_once('[') {
        Some((name, index)) => (index.strip_suffix(']')?.trim() == "0").then_some(name.trim_end())?,
        None => step,
    };
    (!name.is_empty()).then_some(name)
}

/// `resolveNode("table._row")`: the instance manager of the subform the last step names after `_` (the SOM instance manager shortcut), when the
/// rest of the expression reaches a node holding instances of it (with no rest, the nearest container that does); `null`
/// otherwise.
fn manager_by_som(ctx: &mut Context, from: usize, expr: &str) -> JsResult<JsValue> {
    let (parent, last, descend) = last_step(expr.trim());
    let Some(name) = last.strip_prefix('_').and_then(manager_name) else { return Ok(JsValue::null()) };
    let at = {
        let h = host(ctx)?.borrow();
        // The first node the rest of the expression reaches that holds instances of `name` (`row[*]._item`); with no
        // rest, the node itself or the nearest container of it, as a bare name is looked up.
        let candidates: Vec<usize> = match parent {
            Some(p) => resolve_som(&h, from, p),
            None => {
                let mut up = vec![from];
                let mut at = h.nodes.get(from).and_then(|n| n.parent);
                while let Some(p) = at
                    && up.len() <= MAX_DEPTH
                {
                    up.push(p);
                    at = h.nodes.get(p).and_then(|n| n.parent);
                }
                up
            }
        };
        // only subforms have instance managers
        let subform = |i: usize| h.nodes.get(i).is_some_and(|n| n.kind == XfaKind::Subform);
        if descend {
            // `form1.._row`: the parent of the first `row` subform under a node reached
            candidates
                .into_iter()
                .find_map(|p| descendants_named(&h, p, name, 0).into_iter().find(|&i| subform(i)).and_then(|i| h.nodes.get(i).and_then(|n| n.parent)))
        } else {
            candidates.into_iter().find(|&p| first_subform(&h, p, name).is_some())
        }
    };
    match at {
        Some(p) => instance_manager(ctx, p, name),
        None => Ok(JsValue::null()),
    }
}

/// `resolveNode(som)` / `resolveNodes(som)` bound to node `from`.
pub(super) fn resolver(ctx: &mut Context, from: usize, many: bool) -> JsResult<JsValue> {
    let key = ObjectInitializer::new(ctx)
        .property(js_string!("from"), JsValue::from(from as f64), Attribute::READONLY)
        .property(js_string!("many"), JsValue::from(many), Attribute::READONLY)
        .build();
    fn resolve(_: &JsValue, args: &[JsValue], key: &JsObject, ctx: &mut Context) -> JsResult<JsValue> {
        let from = key.get(js_string!("from"), ctx)?.to_number(ctx)? as usize;
        let many = key.get(js_string!("many"), ctx)?.to_boolean();
        let expr = text(&arg(args, 0), ctx)?;
        let found = resolve_som(&host(ctx)?.borrow(), from, &expr);
        // An expression that runs into an object's properties (`ui.#textEdit`, `border.edge[1]`),
        // for some of the objects it names at least: a child named as the property comes first
        // for each object on its own, in place ((child, "")).
        // a path through a subform's variables names a script object, unless a real child is named `variables`
        let real_variables = through_variables(&expr) && names_a_variables_child(&host(ctx)?.borrow(), from, &expr);
        if !many && found.is_empty() && through_variables(&expr) && !real_variables {
            return object_by_som(ctx, from, &expr);
        }
        let props = props::resolve_into_props(&host(ctx)?.borrow(), from, &expr);
        if let Some((node, path)) = props.first().cloned() {
            {
                // Edges and corners reached past those a border lists come into being.
                let mut h = host(ctx)?.borrow_mut();
                let reached = if many { props.as_slice() } else { props.get(..1).unwrap_or_default() };
                reached.iter().filter(|(_, p)| !p.is_empty()).for_each(|(n, p)| h.instantiate(*n, p));
            }
            return match (many, path.is_empty()) {
                (true, _) => props::list_object(ctx, props),
                (false, true) => node_object(ctx, node),
                (false, false) => props::prop_object(ctx, node, &path),
            };
        }
        if many {
            return list_object(ctx, &found);
        }
        match found.first() {
            Some(i) => node_object(ctx, *i),
            // through a real `variables` child the path stays among nodes
            None if real_variables => Ok(JsValue::null()),
            None if expr.trim().rsplit('.').next().is_some_and(|l| l.starts_with('_')) => manager_by_som(ctx, from, &expr),
            None => object_by_som(ctx, from, &expr),
        }
    }
    Ok(function(ctx, NativeFunction::from_copy_closure_with_captures(resolve, key)).into())
}

/// `resolveNode("form1.calcs")` or `resolveNode("calcs")` naming a script object rather than a node: the object, or `null`.
fn object_by_som(ctx: &mut Context, from: usize, expr: &str) -> JsResult<JsValue> {
    let (parent, name) = match expr.rsplit_once('.') {
        Some((p, n)) => (Some(p), n),
        None => (None, expr),
    };
    // `form1.#variables[0].calcs`, `form1.variables.calcs`: the step names where a subform keeps its objects, not a node
    let (parent, through) = match parent {
        Some(p) if is_variables_step(p) => (None, true),
        Some(p) => match p.rsplit_once('.') {
            Some((before, last)) if is_variables_step(last) => (Some(before), true),
            _ => (Some(p), false),
        },
        None => (None, false),
    };
    let node = |ctx: &mut Context| -> JsResult<Option<usize>> {
        Ok(match parent {
            Some(p) => resolve_som(&host(ctx)?.borrow(), from, p).first().copied(),
            None => Some(from),
        })
    };
    // `form1.#variables[0]` itself
    if is_variables_step(name) {
        return match node(ctx)? {
            Some(i) => variables_object(ctx, i),
            None => Ok(JsValue::null()),
        };
    }
    let name = name.split('[').next().unwrap_or(name);
    let found = match (parent, through) {
        (None, false) => super::objects::scoped_object(ctx, from, name)?,
        _ => match node(ctx)? {
            Some(i) => super::objects::child_object(ctx, i, name)?,
            None => JsValue::undefined(),
        },
    };
    Ok(if found.is_undefined() { JsValue::null() } else { found })
}

/// A SOM step naming where a subform keeps its script objects: `#variables[0]` or `variables`.
fn is_variables_step(step: &str) -> bool {
    step == "variables" || step.split('[').next() == Some("#variables")
}

/// Whether the `variables` step of `expr` is a real child of that name (`form1.page1.variables.border`), not the subform's
/// script variables.
fn names_a_variables_child(h: &XHost, from: usize, expr: &str) -> bool {
    let steps: Vec<&str> = expr.split('.').collect();
    steps.iter().position(|s| is_variables_step(s)).is_some_and(|i| !resolve_som(h, from, &steps[..=i].join(".")).is_empty())
}

/// Whether a SOM expression goes through a subform's variables (`form1.#variables[0].calcs`).
fn through_variables(expr: &str) -> bool {
    expr.split('.').any(is_variables_step)
}

/// `subform.variables` (or `resolveNode("subform.#variables[0]")`): an object whose members are the script objects the subform at
/// `idx` declares, with `resolveNode(name)` for one of them.
fn variables_object(ctx: &mut Context, idx: usize) -> JsResult<JsValue> {
    let target = ObjectInitializer::new(ctx).property(JsString::from(IDX), JsValue::from(idx as f64), Attribute::READONLY).build();
    Ok(JsProxy::builder(target).get(variables_get).build(ctx)?.into())
}

fn variables_get(_: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let key = arg(args, 1);
    if key.as_symbol().is_some() {
        return Ok(JsValue::undefined());
    }
    let idx = match arg(args, 0).as_object() {
        Some(t) => t.get(JsString::from(IDX), ctx)?.as_number().map(|n| n as usize),
        None => None,
    };
    let Some(idx) = idx else { return Ok(JsValue::undefined()) };
    let name = text(&key, ctx)?;
    if name == "resolveNode" {
        let key = ObjectInitializer::new(ctx).property(js_string!("idx"), JsValue::from(idx as f64), Attribute::READONLY).build();
        fn named(_: &JsValue, args: &[JsValue], key: &JsObject, ctx: &mut Context) -> JsResult<JsValue> {
            let idx = key.get(js_string!("idx"), ctx)?.to_number(ctx)? as usize;
            let expr = text(&arg(args, 0), ctx)?;
            let name = expr.rsplit('.').next().unwrap_or(&expr).split('[').next().unwrap_or("").to_string();
            let found = super::objects::child_object(ctx, idx, &name)?;
            Ok(if found.is_undefined() { JsValue::null() } else { found })
        }
        return Ok(function(ctx, NativeFunction::from_copy_closure_with_captures(named, key)).into());
    }
    super::objects::child_object(ctx, idx, &name)
}

/// `event.target` is the Acrobat document when an event is the form's own (`myDoc.resetForm([...])`, `myDoc.URL`): what a
/// form's scripts ask of it, for a name no child of the node has.
fn document_property(ctx: &mut Context, name: &str) -> JsResult<Option<JsValue>> {
    Ok(Some(match name {
        "resetForm" => function(ctx, NativeFunction::from_fn_ptr(super::globals::reset_data)).into(),
        "URL" | "path" | "documentFileName" => s(&host(ctx)?.borrow().doc.file_name),
        "numPages" => JsValue::from(host(ctx)?.borrow().doc.page_count as f64),
        "getField" | "info" => function(ctx, NativeFunction::from_fn_ptr(sink_apply)).into(),
        "mailDoc" | "submitForm" | "saveAs" | "closeDoc" | "importDataObject" => function(ctx, NativeFunction::from_fn_ptr(noop)).into(),
        "dirty" => JsValue::from(false),
        _ => return Ok(None),
    }))
}

/// Whether `v` reads as a measurement (`2in`, `12.5mm`, `-3pt`, `10`): a number and, perhaps, a unit.
fn is_measurement(v: &str) -> bool {
    let v = v.trim();
    let split = v.find(|c: char| c.is_ascii_alphabetic() || c == '%').unwrap_or(v.len());
    let (num, unit) = v.split_at(split);
    num.trim().parse::<f64>().is_ok_and(f64::is_finite) && matches!(unit.trim(), "" | "pt" | "mm" | "cm" | "in" | "mp")
}

#[cfg(test)]
#[path = "scope_tests.rs"]
mod scope_tests;
