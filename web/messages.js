// What the page says itself, before Flequit is open and when the login ends.
// Everything else is Flequit's own text (crates/flequit-ui/i18n).

const english = {
  loading: "Loading…",
  failed: "Flequit could not start",
  again: "Try again",
  logIn: "Log in",
  signOut: "Sign out",
  loginFailed: "The login did not work",
  loginFailedWhy: "It took too long, or was started in another browser. Log in again.",
  notHere: "This server cannot be used in a browser",
  notHereWhy: "Its operator cannot read what is on it, so it cannot show it here either. Use the app.",
  noUser: "Start in the app first",
  noUserWhy:
    "There is nothing on this account yet. Log in to this server once from the Flequit app (Settings > Data sync), then come back here.",
  look: "Look again",
  waiting: "Approve this browser",
  waitingHow:
    "On a device where you use Flequit, or in a browser approved before, open Settings > Account and approve this browser if it shows this code:",
  delegation:
    "Approving it also lets this server sign the changes you make in browsers for you.",
  account: "Logged in as",
  noDevice: "If you have no such device at hand, enter your recovery key. It does not leave this browser.",
  recoveryKey: "Recovery key",
  approve: "Approve with the recovery key",
  wrongKey: "This is not the recovery key of this account.",
  noCrypto: "This browser cannot use recovery keys. Approve it from another device, or use a newer browser.",
  approveFailed: "The approval did not work. Try again.",
  offline: "Could not reach the server. Try again.",
  signedOut: "You are signed out",
  signedOutWhy: "This browser was signed out, or was not used for a long time.",
  newVersion: "The server has a newer version of this page.",
  reload: "Reload",
};

const japanese = {
  loading: "読み込んでいます…",
  failed: "Flequit を始められませんでした",
  again: "やり直す",
  logIn: "ログイン",
  signOut: "サインアウト",
  loginFailed: "ログインできませんでした",
  loginFailedWhy:
    "時間がかかりすぎたか、別のブラウザで始めたログインです。もう一度ログインしてください。",
  notHere: "このサーバはブラウザから使えません",
  notHereWhy:
    "運営者にも中身が読めないサーバなので、ここでも表示できません。アプリを使ってください。",
  noUser: "先にアプリで始めてください",
  noUserWhy:
    "このアカウントには、まだ何もありません。Flequit のアプリ（設定 > データの同期）で一度このサーバにログインしてから、もう一度開いてください。",
  look: "もう一度確かめる",
  waiting: "このブラウザを承認してください",
  waitingHow:
    "Flequit を使っている端末か、承認済みのブラウザで「設定 > アカウント」を開き、次のコードと同じものが出ていれば承認してください。",
  delegation:
    "承認すると、ブラウザでの変更に、このサーバがあなたの代わりに署名することも認めます。",
  account: "ログイン中のアカウント:",
  noDevice:
    "そのような端末が手元に無ければ、復旧鍵を入れてください。復旧鍵はこのブラウザの外へ送りません。",
  recoveryKey: "復旧鍵",
  approve: "復旧鍵で承認",
  wrongKey: "このアカウントの復旧鍵ではありません。",
  noCrypto:
    "このブラウザでは復旧鍵を使えません。別の端末で承認するか、新しいブラウザを使ってください。",
  approveFailed: "承認できませんでした。もう一度試してください。",
  offline: "サーバにつながりません。もう一度試してください。",
  signedOut: "サインアウトしました",
  signedOutWhy: "このブラウザはサインアウトされたか、長い間使われていませんでした。",
  newVersion: "このページの新しい版があります。",
  reload: "開き直す",
};

const isJapanese = /^ja\b/i.test(navigator.language);
document.documentElement.lang = isJapanese ? "ja" : "en";

export const texts = isJapanese ? japanese : english;

const make = (name, properties = {}, children = []) => {
  const element = Object.assign(document.createElement(name), properties);
  element.append(...children);
  return element;
};

const message = document.getElementById("message");

// Shows a message over the page. A line is a text, or an element made by the
// caller. `buttons` are { label, act }; the first one is the one to use, unless
// it says `isAside`.
export const show = ({ title, lines, buttons = [] }) => {
  const heading = make("h1", { textContent: title, tabIndex: -1 });
  const paragraphs = lines.map((line) =>
    typeof line === "string" ? make("p", { textContent: line }) : line,
  );
  const row = buttons.map(({ label, act, isAside }, index) =>
    make("button", {
      type: "button",
      textContent: label,
      className: index === 0 && !isAside ? "primary" : "",
      onclick: act,
    }),
  );
  message.replaceChildren(make("div", {}, [heading, ...paragraphs, make("p", {}, row)]));
  message.hidden = false;
  heading.focus();
};

export const hide = () => {
  message.replaceChildren();
  message.hidden = true;
};

// A form with one field. `act` gives the problem to show, or nothing.
export const field = ({ label, button, act }) => {
  const input = make("input", { type: "password", autocomplete: "off", spellcheck: false });
  const submit = make("button", { type: "submit", textContent: button });
  const problem = make("p", { className: "problem" });
  problem.setAttribute("role", "alert");
  const form = make("form", {}, [
    make("label", {}, [label, input]),
    submit,
    problem,
  ]);
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    if (input.value.trim() === "") return;
    submit.disabled = true;
    problem.textContent = "";
    problem.textContent = (await act(input.value)) ?? "";
    submit.disabled = false;
  });
  return form;
};

export const code = (value) => make("p", { className: "code", textContent: value });

export const offerReload = () => {
  if (document.getElementById("update")) return;
  const button = make("button", {
    type: "button",
    textContent: texts.reload,
    onclick: () => location.reload(),
  });
  const bar = make("div", { id: "update" }, [texts.newVersion, button]);
  bar.setAttribute("role", "status");
  document.body.append(bar);
};
