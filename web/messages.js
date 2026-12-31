// What the page says itself, before Flequit is open and when the login ends.
// Everything else is Flequit's own text (crates/client/flequit-ui/i18n).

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
  noUser: "There is nothing on this account yet",
  useApp:
    "If you use the Flequit app, log in to this server once from there (Settings > Data sync), then look again here. Your tasks come along.",
  startHere:
    "If you do not use the app, you can start here. The server then signs the changes you make for you. You can add the app later.",
  cannotStart:
    "To start here without the app, you need more than a password: add a passkey to your account, then log in again with the passkey.",
  openAccount: "Change how you log in",
  logInAgain: "Log in again",
  name: "Your name, as people you share with see it",
  start: "Start without the app",
  writeDown: "Write down your recovery key",
  writeDownWhy:
    "You need it to add the app, and to get in when you have no approved browser. It is shown only now: neither you nor the operator of the server can look it up later.",
  copy: "Copy",
  copied: "Copied",
  written: "I have kept it",
  checkKey: "Enter your recovery key",
  checkKeyWhy: "From where you kept it, to be sure that it is right. It does not leave this browser.",
  finish: "Start",
  showAgain: "Show it again",
  notTheKey: "This is not the key that was shown.",
  cannotMakeKey: "This browser cannot make a recovery key. Use a newer browser, or start in the app.",
  startedElsewhere:
    "Somebody has started on this account in another place in the meantime. The key you wrote down here is of no use.",
  startFailed: "That did not work. Try again.",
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
  noUser: "このアカウントには、まだ何もありません",
  useApp:
    "Flequit のアプリを使っているなら、アプリ（設定 > データ同期）で一度このサーバにログインしてから、もう一度確かめてください。アプリのタスクをここでも使えます。",
  startHere:
    "アプリを使っていなければ、ここで始められます。変更には、このサーバがあなたの代わりに署名します。アプリは後から足せます。",
  cannotStart:
    "アプリを使わずにここで始めるには、パスワードだけでは足りません。アカウントにパスキーを足し、そのパスキーでログインし直してください。",
  openAccount: "ログイン方法を変える",
  logInAgain: "ログインし直す",
  name: "あなたの名前（共有する相手にも見えます）",
  start: "アプリを使わずに始める",
  writeDown: "復旧鍵を書き留めてください",
  writeDownWhy:
    "アプリを足すときと、承認済みのブラウザが無いときに要ります。表示するのは今だけです。後からは、あなたにもサーバの運営者にも調べられません。",
  copy: "コピー",
  copied: "コピーしました",
  written: "控えました",
  checkKey: "復旧鍵を入れてください",
  checkKeyWhy: "正しく控えられたことを、控えから入れて確かめます。復旧鍵はこのブラウザの外へ送りません。",
  finish: "始める",
  showAgain: "もう一度見る",
  notTheKey: "表示した復旧鍵と違います。",
  cannotMakeKey:
    "このブラウザでは復旧鍵を作れません。新しいブラウザを使うか、アプリで始めてください。",
  startedElsewhere:
    "その間に、このアカウントは別の所で始められました。ここで控えた復旧鍵は使えません。",
  startFailed: "始められませんでした。もう一度試してください。",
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

// A form with one field. `act` gives the problem to show, or nothing. What is
// typed is hidden unless it `isShown`.
export const field = ({ label, button, act, isShown = false, maxLength = 200 }) => {
  const input = make("input", {
    type: isShown ? "text" : "password",
    autocomplete: "off",
    spellcheck: false,
    maxLength,
  });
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

// A longer text to write down.
export const secret = (value) => make("p", { className: "secret", textContent: value });

export const button = ({ label, act }) =>
  make("button", { type: "button", textContent: label, onclick: act });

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
