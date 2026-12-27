// Starts the browser build: loads the program and the Japanese font together.

import init, { start } from "./pkg/flequit_web.js";

const status = document.getElementById("status");

// Slint takes text from an `<input>` it puts next to the canvas. Browsers
// disagree on the events around an input method (Japanese, Android keyboards):
//
// - Safari reports the Enter that confirms a conversion after the conversion
//   has ended, as an ordinary Enter with the code 229. It would submit the field.
// - Safari also announces the confirmed text in an `input` event that Slint
//   takes for typing, on top of `compositionend`. The text would arrive twice.
//
// The composition events alone carry everything Slint needs, so the rest is
// kept from it.
const INPUT_METHOD = 229;
const isLeftToComposition = (event) =>
  event.type === "input"
    ? /Composition/.test(event.inputType ?? "")
    : event.keyCode === INPUT_METHOD && !event.isComposing && event.key.length > 1;

for (const type of ["keydown", "input"]) {
  window.addEventListener(
    type,
    (event) => {
      if (isLeftToComposition(event)) event.stopImmediatePropagation();
    },
    { capture: true },
  );
}

const load = async (path) => {
  const response = await fetch(path);
  if (!response.ok) throw new Error(`${path}: HTTP ${response.status}`);
  return new Uint8Array(await response.arrayBuffer());
};

try {
  const [font] = await Promise.all([load("./pkg/japanese.ttf"), init()]);
  status.remove();
  start(navigator.language.split("-")[0], font);
} catch (error) {
  // winit leaves the event loop to the browser by throwing.
  if (!/exceptions for control flow/.test(String(error))) {
    status.textContent = `Failed to start: ${error}`;
    document.body.append(status);
    throw error;
  }
}
