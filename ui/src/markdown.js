/*
 *  Copyright 2026 Colliery Software
 *  SPDX-License-Identifier: Apache-2.0
 *
 *  Mermaid for the Markdown component (CLOACINA-T-1532, markdown.rs).
 *
 *  Mermaid is bundled with the UI: index.html copies vendor/mermaid-<version>
 *  to dist/, and this file imports it from the same origin the first time a
 *  doc has a diagram. No CDN, so it works offline.
 *
 *  Each `.app-mermaid` block holds its source in `.app-mermaid__source`. A
 *  drawn block gets `data-state="ok"` and a `.app-mermaid__diagram`; a block
 *  that fails gets `data-state="error"` and a `.app-mermaid__error` line, and
 *  its source stays in view. The colours are the Aurora tokens of the active
 *  theme; a theme change draws every block again.
 */

const MERMAID_URL = "/mermaid-12.4.1/mermaid.esm.min.mjs";

let loading = null;
let queue = Promise.resolve();
let watching = false;
let next = 0;

function loadMermaid() {
  if (!loading) {
    loading = import(MERMAID_URL)
      .then((m) => m.default)
      .catch((e) => {
        loading = null;
        throw e;
      });
  }
  return loading;
}

// The Aurora colour tokens of the active theme, resolved by the browser
// (they are `light-dark()` values) to the rgb() form Mermaid reads.
function themeVariables() {
  const probe = document.createElement("span");
  probe.style.display = "none";
  document.body.appendChild(probe);
  const token = (name) => {
    probe.style.color = `var(--${name})`;
    return getComputedStyle(probe).color;
  };
  const vars = {
    background: token("panel"),
    mainBkg: token("panel-2"),
    primaryColor: token("panel-2"),
    primaryTextColor: token("fg"),
    primaryBorderColor: token("ice"),
    nodeBorder: token("ice"),
    secondaryColor: token("inset"),
    tertiaryColor: token("panel"),
    lineColor: token("edge"),
    textColor: token("fg"),
    titleColor: token("fg-bright"),
    clusterBkg: token("inset"),
    clusterBorder: token("border"),
    edgeLabelBackground: token("panel"),
    noteBkgColor: token("panel-2"),
    noteTextColor: token("fg"),
    noteBorderColor: token("border"),
    errorBkgColor: token("panel"),
    errorTextColor: token("bad"),
    fontFamily: getComputedStyle(document.documentElement).getPropertyValue("--font-sans").trim(),
  };
  probe.remove();
  const [r, g, b] = (vars.background.match(/\d+(\.\d+)?/g) || ["255", "255", "255"]).map(Number);
  vars.darkMode = 0.2126 * r + 0.7152 * g + 0.0722 * b < 128;
  return vars;
}

function clear(block) {
  block.querySelectorAll(".app-mermaid__diagram, .app-mermaid__error").forEach((n) => n.remove());
}

function showError(block, message) {
  clear(block);
  const line = document.createElement("p");
  line.className = "app-mermaid__error";
  line.setAttribute("role", "alert");
  line.textContent = `Diagram error: ${message}`;
  block.appendChild(line);
  block.dataset.state = "error";
}

async function draw(mermaid, block) {
  const source = block.querySelector(".app-mermaid__source code").textContent;
  const id = `app-mermaid-${++next}`;
  try {
    const { svg } = await mermaid.render(id, source);
    clear(block);
    const diagram = document.createElement("div");
    diagram.className = "app-mermaid__diagram";
    // Mermaid's own output in strict mode (sanitised with DOMPurify).
    diagram.innerHTML = svg;
    block.appendChild(diagram);
    block.dataset.state = "ok";
  } catch (e) {
    // A failed render can leave its scratch element in the body.
    document.getElementById(`d${id}`)?.remove();
    document.getElementById(id)?.remove();
    showError(block, (e && e.message ? e.message : String(e)).split("\n")[0]);
  }
}

async function drawAll(blocks) {
  let mermaid;
  try {
    mermaid = await loadMermaid();
  } catch (e) {
    blocks.forEach((b) => showError(b, "Mermaid could not be loaded"));
    return;
  }
  watchTheme();
  mermaid.initialize({
    startOnLoad: false,
    securityLevel: "strict",
    theme: "base",
    themeVariables: themeVariables(),
    suppressErrorRendering: true,
  });
  for (const block of blocks) {
    if (block.isConnected) await draw(mermaid, block);
  }
}

// A theme change (the toggle sets data-theme and the inline color-scheme on
// <html>; "system" follows the OS) draws every block on the page again.
function watchTheme() {
  if (watching) return;
  watching = true;
  const again = () => renderDiagrams(document);
  new MutationObserver(again).observe(document.documentElement, {
    attributes: true,
    attributeFilter: ["data-theme", "style"],
  });
  window.matchMedia("(prefers-color-scheme: dark)").addEventListener("change", again);
}

/** Draws each `.app-mermaid` block under `container`, one at a time. */
export function renderDiagrams(container) {
  const blocks = Array.from(container.querySelectorAll(".app-mermaid"));
  if (blocks.length === 0) return;
  queue = queue.then(() => drawAll(blocks));
}
