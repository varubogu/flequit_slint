// Starts Flequit in the browser: loads the program, the Japanese font and the
// data, and asks before the page is closed with changes still on their way.

import { logIn } from "./login.js";
import init, { connect, is_unsafe_to_leave, reconnect } from "./pkg/flequit_web.js";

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

let isOpen = false;

window.addEventListener("online", () => {
  if (isOpen) reconnect();
});

// Asked first, so that what is still to be sent is on its way when the page goes.
window.addEventListener("beforeunload", (event) => {
  if (isOpen && is_unsafe_to_leave()) event.preventDefault();
});
// Phones close a page in the background without asking.
document.addEventListener("visibilitychange", () => {
  if (isOpen && document.visibilityState === "hidden") is_unsafe_to_leave();
});

try {
  const [font, session] = await Promise.all([load("./pkg/japanese.ttf"), logIn(), init()]);
  const { server, token, user, root, email } = session;
  const flequit = await connect(server, token, user, root, email);
  status.remove();
  isOpen = true;
  flequit.open(navigator.language, font);
} catch (error) {
  // winit leaves the event loop to the browser by throwing.
  if (!/exceptions for control flow/.test(String(error))) {
    isOpen = false;
    status.textContent = `Could not start: ${error.message ?? error}`;
    document.body.append(status);
    throw error;
  }
}
