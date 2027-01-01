// An annotation session on the page, as T3 Code's `PickPreload.ts` (MIT), without its
// panels: those are Perihelion's own, outside the page, so nothing the user writes is here.
// WKWebView evaluates this function body in a dedicated, isolated world, in the main frame.
// The page can see and change what is drawn, never this state or the session's token.
// Arguments, all always given: op, token, seen, tool, property, value, color.
if (window !== window.top) return null;
if (op !== "start") {
  const running = globalThis.perihelionAnnotation;
  return running?.token === token ? running.run(op, { seen, tool, property, value }) : null;
}
// One thing at a time on a page: the element picker and an older session end.
globalThis.perihelionPicker?.finish(null);
globalThis.perihelionAnnotation?.end();
const root = document.documentElement;
if (!root) return null;

const MAX_TARGETS = 20;
const MAX_POINTS = 500;
const MAX_CHANGES = 200;
const MAX_HTML = 500;
const href = location.href;
const cleanups = [];
const elements = [];
let regions = [];
let strokes = [];
let changes = [];
const history = [];
let steps = null;
let current = "select";
let drag = null;
let hovered = null;
let revision = 1;
let waiter = null;
let over = false;

const make = (css, tag = "div") => {
  const node = document.createElement(tag);
  node.style.cssText = css;
  return node;
};
const host = make(
  "all:initial!important;position:fixed!important;inset:0!important;width:100%!important;" +
    "height:100%!important;max-width:none!important;max-height:none!important;margin:0!important;" +
    "border:0!important;padding:0!important;overflow:visible!important;background:transparent!important;" +
    "display:block!important;pointer-events:auto!important;z-index:2147483647!important;cursor:crosshair!important",
);
host.setAttribute("aria-hidden", "true");
host.popover = "manual";
const layer = host.attachShadow({ mode: "closed" });
const box = (fill = 15) => {
  const node = make(
    "position:fixed;display:none;box-sizing:border-box;pointer-events:none;border-radius:3px;border:2px solid",
  );
  node.style.borderColor = color;
  node.style.background = `color-mix(in srgb, ${color} ${fill}%, transparent)`;
  layer.appendChild(node);
  return node;
};
const place = (node, rect) => {
  if (!rect || rect.width <= 0 || rect.height <= 0) return (node.style.display = "none");
  Object.assign(node.style, {
    display: "block", left: `${rect.x}px`, top: `${rect.y}px`,
    width: `${rect.width}px`, height: `${rect.height}px`,
  });
};
const hover = box(10);
const marquee = box(10);
const NS = "http://www.w3.org/2000/svg";
const svg = document.createElementNS(NS, "svg");
svg.style.cssText = "position:fixed;inset:0;width:100%;height:100%;overflow:visible;pointer-events:none";
layer.appendChild(svg);

const domRect = (node) => {
  const r = node.getBoundingClientRect();
  return { x: r.left, y: r.top, width: r.width, height: r.height };
};
const between = (a, b) => ({
  x: Math.min(a.x, b.x), y: Math.min(a.y, b.y),
  width: Math.abs(a.x - b.x), height: Math.abs(a.y - b.y),
});
const inside = (rect, x, y) =>
  x >= rect.x && x <= rect.x + rect.width && y >= rect.y && y <= rect.y + rect.height;
const at = (x, y) =>
  document.elementsFromPoint(x, y).find((node) => node !== host && node !== root && node !== document.body);

// What may be said of an element. Never a `value` attribute or property, and nothing a
// user can have typed: the text of text areas and editable blocks is left out, and a
// password, hidden or card field is its kind alone.
const SECRET = /^(current|new)-password$|^cc-|^one-time-code$/;
const secret = (node) => {
  if (!/^(INPUT|TEXTAREA|SELECT)$/.test(node.tagName)) return false;
  const tokens = (node.getAttribute("autocomplete") || "").toLowerCase().split(/\s+/);
  return node.getAttribute("type")?.toLowerCase() === "password" ||
    node.getAttribute("type")?.toLowerCase() === "hidden" ||
    tokens.some((part) => SECRET.test(part)) || Boolean(globalThis.perihelionSecrets?.has(node));
};
const SAID = [
  "id", "class", "type", "name", "role", "alt", "title", "placeholder", "for", "href", "src",
  "disabled", "aria-label", "aria-expanded", "aria-selected", "data-testid",
];
// Without user, password, query and fragment, where tokens are.
const address = (text) =>
  /^\s*data:/i.test(text) ? "data:" : text.split(/[?#]/)[0].replace(/\/\/[^/@]*@/, "//");
const markup = (element) => {
  let out = "";
  let seenNodes = 0;
  const walk = (node) => {
    if (out.length >= MAX_HTML || ++seenNodes > 200) return;
    if (node.nodeType === 3) {
      const text = node.nodeValue.slice(0, MAX_HTML).replace(/\s+/g, " ");
      if (text.trim()) out += text.replace(/</g, "&lt;");
      return;
    }
    if (node.nodeType !== 1 || /^(script|style|noscript|template)$/i.test(node.localName)) return;
    const hide = secret(node);
    out += `<${node.localName}`;
    for (const name of hide ? ["type", "name", "autocomplete"] : SAID) {
      const value = node.getAttribute(name);
      if (value === null) continue;
      const said = name === "href" || name === "src" ? address(value) : value;
      out += ` ${name}="${said.slice(0, 80).replace(/"/g, "&quot;")}"`;
    }
    out += ">";
    const typed = node.localName === "textarea" || node.isContentEditable ||
      node.closest('[role="textbox"]') !== null;
    if (hide || /^(input|img|br|hr|meta|link|source)$/.test(node.localName)) return;
    if (!typed) for (const child of node.childNodes) walk(child);
    else out += "…";
    out += `</${node.localName}>`;
  };
  walk(element);
  return out.slice(0, MAX_HTML);
};
const selector = (element) => {
  const parts = [];
  for (let node = element; node?.nodeType === 1 && parts.length < 8; node = node.parentElement) {
    if (/^[A-Za-z][\w-]{0,40}$/.test(node.id)) {
      parts.unshift(`#${node.id}`);
      break;
    }
    let index = 1;
    for (let prev = node.previousElementSibling; prev && index < 1000; prev = prev.previousElementSibling) {
      if (prev.localName === node.localName) index++;
    }
    parts.unshift(node === root ? "html" : `${node.localName}:nth-of-type(${index})`);
  }
  return parts.join(" > ").slice(0, 300);
};
const STYLES = [
  "font-family", "font-size", "font-weight", "line-height", "color", "background-color",
  "opacity", "border-radius", "border-color", "border-width", "padding", "margin", "gap",
  "width", "height",
];
const styleLine = (element) => {
  const computed = getComputedStyle(element);
  return ["display", ...STYLES]
    .map((name) => `${name}: ${computed.getPropertyValue(name).slice(0, 80)}`)
    .join("; ")
    .slice(0, 600);
};

// Styles tried out, taken back when the session ends.
const longhands = (property) => {
  const scratch = document.createElement("div").style;
  scratch.setProperty(property, "initial");
  return scratch.length ? Array.from(scratch) : [property];
};
const inline = (element, names) =>
  names.map((name) => {
    const value = element.style.getPropertyValue(name);
    // Where `record.js` hides a secret field, what lies under it is the page's own.
    const under = value === "transparent" && globalThis.perihelionBeneath?.get(element)?.get(name);
    return [name, ...(under || [value, element.style.getPropertyPriority(name)])];
  });
const putBack = (element, saved) => {
  for (const [name] of saved) element.style.removeProperty(name);
  for (const [name, value, priority] of saved) {
    if (value) element.style.setProperty(name, value, priority);
  }
  if (!element.getAttribute("style")) element.removeAttribute("style");
};

const step = (inverse) => steps?.push(inverse);
const act = (action) => {
  steps = [];
  action();
  if (steps.length) history.push(steps);
  if (history.length > 200) history.shift();
  steps = null;
  changed();
};

const draw = (target) => {
  if (target.element.isConnected) target.rect = domRect(target.element);
  place(target.box, target.element.isConnected ? target.rect : null);
  const label = target.label.style;
  label.display = target.element.isConnected ? "block" : "none";
  label.left = `${Math.max(4, target.rect.x)}px`;
  label.top = `${Math.max(4, target.rect.y - 20)}px`;
};
const attach = (target) => {
  elements.push(target);
  layer.append(target.box, target.label);
  draw(target);
};
const detach = (target) => {
  elements.splice(elements.indexOf(target), 1);
  target.box.remove();
  target.label.remove();
};
const select = (element) => {
  if (elements.length >= MAX_TARGETS || elements.some((t) => t.element === element)) return;
  const label = make(
    "position:fixed;pointer-events:none;white-space:nowrap;max-width:280px;overflow:hidden;" +
      "text-overflow:ellipsis;border-radius:4px;padding:1px 6px;font:600 11px/16px system-ui,sans-serif;color:white",
  );
  label.style.background = color;
  label.textContent = element.localName.slice(0, 40);
  const target = { element, box: box(), label, rect: domRect(element), saved: new Map() };
  attach(target);
  step(() => detach(target));
};
const deselect = (target) => {
  const saved = [...target.saved.values()].flat();
  const tried = inline(target.element, saved.map(([name]) => name));
  const records = changes.filter((change) => change.target === target);
  putBack(target.element, saved);
  changes = changes.filter((change) => change.target !== target);
  detach(target);
  step(() => {
    attach(target);
    putBack(target.element, tried);
    changes.push(...records);
  });
};
// A click replaces what is picked; Shift adds to it.
const toggle = (element, adding) => {
  const picked = elements.find((t) => t.element === element);
  if (picked) return deselect(picked);
  if (!adding) for (const target of [...elements]) deselect(target);
  select(element);
};

const addRegion = (rect) => {
  if (regions.length >= MAX_TARGETS) return;
  const region = { rect, box: box(6) };
  place(region.box, rect);
  regions.push(region);
  step(() => removeRegion(region, false));
};
const removeRegion = (region, stepped = true) => {
  regions = regions.filter((other) => other !== region);
  region.box.remove();
  if (stepped) step(() => (regions.push(region), layer.appendChild(region.box)));
};
// Buttons and links, and whatever has no elements of its own, whose middle is in the box;
// none found makes the box itself a region.
const boxed = (rect) => {
  const found = [];
  let looked = 0;
  for (const element of document.querySelectorAll("body *")) {
    if (++looked > 5000) break;
    if (element === host) continue;
    const r = domRect(element);
    if (r.width < 2 || r.height < 2 || !inside(rect, r.x + r.width / 2, r.y + r.height / 2)) continue;
    if (element.children.length === 0 || /^(button|a)$/.test(element.localName) ||
        element.getAttribute("role") === "button") {
      found.push({ element, area: r.width * r.height });
    }
  }
  found.sort((a, b) => a.area - b.area);
  if (!found.length) return addRegion(rect);
  for (const { element } of found.slice(0, MAX_TARGETS)) select(element);
};

const addStroke = (stroke) => {
  if (strokes.length >= MAX_TARGETS) return stroke.path.remove();
  strokes.push(stroke);
  step(() => removeStroke(stroke, false));
};
const removeStroke = (stroke, stepped = true) => {
  strokes = strokes.filter((other) => other !== stroke);
  stroke.path.remove();
  if (stepped) step(() => (strokes.push(stroke), svg.appendChild(stroke.path)));
};
const startStroke = (point) => {
  const path = document.createElementNS(NS, "path");
  for (const [name, value] of [
    ["fill", "none"], ["stroke", color], ["stroke-width", "4"],
    ["stroke-linecap", "round"], ["stroke-linejoin", "round"],
  ]) path.setAttribute(name, value);
  svg.appendChild(path);
  return { path, points: [point] };
};
const extend = (stroke, point) => {
  const last = stroke.points[stroke.points.length - 1];
  if (stroke.points.length >= MAX_POINTS || Math.hypot(point.x - last.x, point.y - last.y) < 2) return;
  stroke.points.push(point);
  stroke.path.setAttribute("d", "M" + stroke.points.map((p) => `${p.x} ${p.y}`).join(" L"));
};
const bounds = (points) => {
  const xs = points.map((p) => p.x);
  const ys = points.map((p) => p.y);
  const x = Math.min(...xs) - 2;
  const y = Math.min(...ys) - 2;
  return { x, y, width: Math.max(...xs) + 2 - x, height: Math.max(...ys) + 2 - y };
};

const erase = (x, y) => {
  const target = [...elements].reverse().find((t) => inside(t.rect, x, y));
  if (target) return deselect(target);
  const region = regions.find((r) => inside(r.rect, x, y));
  if (region) return removeRegion(region);
  const stroke = strokes.find((s) => inside(bounds(s.points), x, y));
  if (stroke) removeStroke(stroke);
};

const style = (property, value) => {
  for (const target of elements) {
    const element = target.element;
    if (!element.style) continue;
    const existing = changes.find((c) => c.target === target && c.property === property);
    if (!existing && changes.length >= MAX_CHANGES) continue;
    const before = inline(element, longhands(property));
    if (!target.saved.has(property)) target.saved.set(property, before);
    const change = existing ?? {
      target, property, previous: getComputedStyle(element).getPropertyValue(property).trim().slice(0, 200),
    };
    const earlier = change.value;
    change.value = value;
    if (!existing) changes.push(change);
    element.style.setProperty(property, value, "important");
    step(() => {
      putBack(element, before);
      if (existing) change.value = earlier;
      else changes = changes.filter((c) => c !== change);
      draw(target);
    });
    draw(target);
  }
};

const status = (cancelled) => {
  const last = elements[elements.length - 1];
  let styles = null;
  if (last) {
    const computed = getComputedStyle(last.element);
    styles = Object.fromEntries(
      STYLES.map((name) => [name, computed.getPropertyValue(name).slice(0, 200)]),
    );
    styles.width = `${last.rect.width}px`;
    styles.height = `${last.rect.height}px`;
  }
  return JSON.stringify({
    token, revision, cancelled, tool: current, elements: elements.length,
    regions: regions.length, drawings: strokes.length, undo: history.length > 0, styles,
  });
};
function changed() {
  revision++;
  waiter?.(status(false));
  waiter = null;
}
const setTool = (tool) => {
  current = tool;
  hover.style.display = marquee.style.display = "none";
  changed();
};
const takeBack = () => {
  const last = history.pop();
  if (!last) return;
  for (const inverse of last.reverse()) inverse();
  changed();
};

const collect = () => {
  hover.style.display = marquee.style.display = "none";
  const picked = elements.map(({ element, rect }) => {
    if (element.isConnected) rect = domRect(element);
    return {
      tag: element.localName.slice(0, 40), selector: selector(element), html: markup(element),
      styles: styleLine(element), rect: [rect.x, rect.y, rect.width, rect.height],
    };
  });
  const shapes = [
    ...elements.map((t) => t.rect), ...regions.map((r) => r.rect), ...strokes.map((s) => bounds(s.points)),
  ];
  // The picture: what is marked and some of what is around it, as far as it is on screen.
  const left = Math.max(0, Math.min(...shapes.map((r) => r.x)) - 20);
  const top = Math.max(0, Math.min(...shapes.map((r) => r.y)) - 20);
  const right = Math.min(innerWidth, Math.max(...shapes.map((r) => r.x + r.width)) + 20);
  const bottom = Math.min(innerHeight, Math.max(...shapes.map((r) => r.y + r.height)) + 20);
  const reply = JSON.stringify({
    token,
    title: document.title.slice(0, 200),
    elements: picked,
    regions: regions.map(({ rect }) => [rect.x, rect.y, rect.width, rect.height]),
    drawings: strokes.length,
    changes: changes.map(({ target, property, previous, value }) => ({
      element: elements.indexOf(target), property, previous, value,
    })),
    shot: shapes.length ? [left, top, right - left, bottom - top] : null,
  });
  // Lets the page repaint without the hover box before it is pictured.
  return new Promise((resolve) => setTimeout(() => resolve(reply), 50));
};

const end = () => {
  if (over) return;
  over = true;
  for (const target of elements) putBack(target.element, [...target.saved.values()].flat());
  for (const cleanup of cleanups) cleanup();
  host.remove();
  waiter?.(status(true));
  waiter = null;
  if (globalThis.perihelionAnnotation?.token === token) delete globalThis.perihelionAnnotation;
};

const listen = (target, type, handler, options) => {
  target.addEventListener(type, handler, { capture: true, ...options });
  cleanups.push(() => target.removeEventListener(type, handler, { capture: true }));
};
// Only the user's own events on the layer over the page; nothing of them reaches it.
const onLayer = (type, handler) =>
  listen(window, type, (event) => {
    if (!event.isTrusted || event.target !== host) return;
    event.preventDefault();
    event.stopImmediatePropagation();
    handler(event);
  }, { passive: false });
const point = (event) => ({ x: event.clientX, y: event.clientY });
onLayer("pointerdown", (event) => {
  if (event.button !== 0) return;
  const { x, y } = point(event);
  if (current === "select") {
    const element = at(x, y);
    if (element) act(() => toggle(element, event.shiftKey));
  } else if (current === "erase") {
    act(() => erase(x, y));
  } else {
    drag = current === "draw" ? { from: { x, y }, stroke: startStroke({ x, y }) } : { from: { x, y } };
  }
});
onLayer("pointermove", (event) => {
  const to = point(event);
  if (drag?.stroke) return extend(drag.stroke, to);
  if (drag) return place(marquee, between(drag.from, to));
  hovered = current === "select" ? to : null;
  const element = hovered && at(to.x, to.y);
  place(hover, element ? domRect(element) : null);
});
onLayer("pointerup", (event) => {
  if (!drag) return;
  const { from, stroke } = drag;
  drag = null;
  marquee.style.display = "none";
  if (stroke) {
    if (stroke.points.length > 1) act(() => addStroke(stroke));
    else stroke.path.remove();
    return;
  }
  const rect = between(from, point(event));
  if (rect.width >= 3 && rect.height >= 3) act(() => boxed(rect));
});
for (const type of ["mousedown", "mouseup", "click", "dblclick", "contextmenu"]) onLayer(type, () => {});
// The layer is over everything, so it hands the wheel on to what scrolls under it.
onLayer("wheel", (event) => {
  let node = at(event.clientX, event.clientY);
  while (node && node !== document.body && node !== root) {
    const overflow = getComputedStyle(node).overflowY + getComputedStyle(node).overflowX;
    if (/auto|scroll/.test(overflow) &&
        (node.scrollHeight > node.clientHeight || node.scrollWidth > node.clientWidth)) break;
    node = node.parentElement;
  }
  (node && node !== document.body && node !== root ? node : window).scrollBy(event.deltaX, event.deltaY);
});
listen(window, "keydown", (event) => {
  if (!event.isTrusted || event.isComposing) return;
  const key = event.key.toLowerCase();
  const tool = { v: "select", r: "region", d: "draw", e: "erase" }[key];
  if (key === "escape") end();
  else if (key === "z" && event.metaKey && !event.shiftKey) takeBack();
  else if (tool && !event.metaKey && !event.ctrlKey && !event.altKey) setTool(tool);
  else return;
  event.preventDefault();
  event.stopImmediatePropagation();
});
const repaint = () => {
  for (const target of elements) draw(target);
  const element = hovered && at(hovered.x, hovered.y);
  place(hover, element ? domRect(element) : null);
};
listen(window, "scroll", repaint, { passive: true });
listen(window, "resize", repaint, { passive: true });
// A session belongs to one address: it ends when the page leaves it, however it does.
for (const type of ["pagehide", "popstate", "hashchange"]) listen(window, type, end);
const show = () => {
  const parent = document.querySelector("dialog:modal") ?? root;
  if (host.parentElement !== parent) parent.appendChild(host);
  try {
    if (!host.matches(":popover-open")) host.showPopover();
  } catch (_) {}
};
show();
const watch = setInterval(() => {
  if (location.href !== href) return end();
  if (!host.isConnected) show();
}, 250);
cleanups.push(() => clearInterval(watch));

globalThis.perihelionAnnotation = {
  token,
  end,
  // What the tests call where a user would point.
  pick: (element, adding) => act(() => toggle(element, adding)),
  region: (rect) => act(() => boxed(rect)),
  run(op, args) {
    if (op === "wait") {
      if (Number(args.seen) < revision) return status(false);
      waiter?.(status(false));
      return new Promise((resolve) => (waiter = resolve));
    }
    if (op === "tool") setTool(args.tool);
    else if (op === "style" && elements.length) {
      act(() => {
        // T3 Code shows a border it is given a width.
        if (args.property === "border-width") style("border-style", "solid");
        style(args.property, args.value);
      });
    } else if (op === "undo") takeBack();
    else if (op === "collect") return collect();
    else if (op === "end") end();
    return null;
  },
};
return "ok";
