// Notes are shared between administrators and rendered as HTML, so anything
// that could run script in another person's session is removed first.
const ALLOWED_TAGS = new Set([
  "a", "b", "blockquote", "br", "code", "col", "colgroup", "div", "em", "font", "h1", "h2", "h3", "h4", "h5", "h6",
  "hr", "i", "img", "input", "li", "mark", "ol", "p", "pre", "s", "small", "span", "strike", "strong", "sub", "sup",
  "table", "tbody", "td", "tfoot", "th", "thead", "tr", "u", "ul",
]);
// Removed with their contents. Any other unknown tag keeps its text.
const DROPPED_TAGS = new Set([
  "applet", "base", "embed", "frame", "frameset", "iframe", "link", "math", "meta", "noscript", "object", "script",
  "style", "svg", "template", "title",
]);
const ALLOWED_ATTRIBUTES = new Set([
  "align", "alt", "checked", "class", "color", "colspan", "face", "height", "href", "rel", "rowspan", "size", "src",
  "start", "style", "target", "title", "type", "width",
]);

const safeUrl = (value: string, image: boolean) => {
  // Browsers ignore control characters and spaces inside a URL scheme.
  const compact = value.replace(/[\u0000-\u0020]/g, "").toLowerCase();
  const scheme = /^([a-z][a-z0-9+.-]*):/.exec(compact)?.[1];
  if (!scheme) return true;
  if (scheme === "http" || scheme === "https") return true;
  return image ? scheme === "blob" || /^data:image\/(?!svg)/.test(compact) : scheme === "mailto" || scheme === "tel";
};

function cleanAttributes(element: Element) {
  for (const { name, value } of Array.from(element.attributes)) {
    const key = name.toLowerCase();
    const allowed = ALLOWED_ATTRIBUTES.has(key)
      && (key !== "href" || safeUrl(value, false))
      && (key !== "src" || safeUrl(value, true))
      && (key !== "style" || !/url\s*\(|expression|@import|\\|position\s*:/i.test(value));
    if (!allowed) element.removeAttribute(name);
  }
}

export function sanitizeNoteHtml(html: string): string {
  // A parsed document is inert: nothing loads or runs while it is cleaned.
  const { body } = new DOMParser().parseFromString(html, "text/html");
  for (const element of Array.from(body.querySelectorAll("*"))) {
    const tag = element.tagName.toLowerCase();
    if (DROPPED_TAGS.has(tag)) element.remove();
    else if (!ALLOWED_TAGS.has(tag) || (tag === "input" && element.getAttribute("type")?.toLowerCase() !== "checkbox")) {
      element.replaceWith(...Array.from(element.childNodes));
    } else cleanAttributes(element);
  }
  return body.innerHTML;
}
