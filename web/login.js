// Who uses the page, and the access token to reach the server with.
//
// The login itself is in a cookie that scripts cannot read. This asks for access
// tokens, which last 15 minutes, and waits until the browser is approved
// (docs/ja/develop/design/data/web-app.md, "ログインと承認").

import { button, code, field, hide, offerReload, secret, show, texts } from "./messages.js";
import { approve, isKeyOf, makeUser, start, Unsupported, WrongKey } from "./recovery.js";

const server = new URL("..", new URL(location.pathname, location.origin)).href;
const POLL = 3000;

class Refused extends Error {
  constructor(status, reason, message) {
    super(message);
    this.status = status;
    this.reason = reason;
    // Read by BrowserTransport.
    this.loginRequired = status === 401;
  }
}

const request = async (method, path, body, token) => {
  const headers = {};
  if (body !== undefined) headers["Content-Type"] = "application/json";
  if (token) headers.Authorization = `Bearer ${token}`;
  const response = await fetch(server + path, {
    method,
    headers,
    body: body === undefined ? undefined : JSON.stringify(body),
    cache: "no-store",
    credentials: "same-origin",
    signal: AbortSignal.timeout(30000),
  });
  const answer = await response.json().catch(() => ({}));
  if (response.ok) return answer.data;
  throw new Refused(
    response.status,
    answer.error?.code,
    answer.error?.message ?? `HTTP ${response.status}`,
  );
};

const goToLogin = () => location.assign(`${server}v1/web/login`);
const loginButton = { label: texts.logIn, act: goToLogin };
// For when the page is on its way elsewhere.
const never = new Promise(() => {});

let session;
let version;

const keep = (answer) => {
  session = answer;
  version ??= answer.version;
  if (answer.version !== version) offerReload();
  return answer;
};

let renewing;
// A new access token. Asked for by several requests at once, it renews once.
const renew = () => {
  renewing ??= request("POST", "v1/web/session/renew", {})
    .then((answer) => keep(answer).access_token)
    .finally(() => {
      renewing = undefined;
    });
  return renewing;
};

const signOut = async (leave) => {
  await request("POST", "v1/web/session/end", {});
  leave();
  location.replace(`${server}app/?signed-out`);
  return never;
};

const showSignedOut = (why = []) =>
  show({ title: texts.signedOut, lines: why, buttons: [loginButton] });

// Logs in with what the address says, or goes on with the login from before.
const begin = async () => {
  const query = new URLSearchParams(location.search);
  if (query.size > 0) history.replaceState(null, "", location.pathname);
  if (query.has("signed-out")) {
    showSignedOut();
    return never;
  }
  const given = query.get("code");
  try {
    return keep(
      given
        ? await request("POST", "v1/web/session", { code: given })
        : await request("POST", "v1/web/session/renew", {}),
    );
  } catch (error) {
    if (error.reason === "SYNC_005") {
      show({ title: texts.notHere, lines: [texts.notHereWhy] });
    } else if (given && error.status >= 400 && error.status < 500) {
      // Going back by itself could go around in circles.
      show({
        title: texts.loginFailed,
        lines: [texts.loginFailedWhy],
        buttons: [loginButton],
      });
    } else if (error.loginRequired) {
      goToLogin();
    } else {
      throw error;
    }
    return never;
  }
};

// Sends with a fresh token when the one at hand has expired.
const withToken = async (method, path, body) => {
  try {
    return await request(method, path, body, session.access_token);
  } catch (error) {
    if (!error.loginRequired) throw error;
    return request(method, path, body, await renew());
  }
};

// For an account without anything: start here, or in the app. Nothing is kept or
// sent before the recovery key is known to be written down, so leaving halfway
// does no harm. Resolves once the user is on the server.
const startHere = (account, leaveButton) =>
  new Promise((done) => {
    const post = (path, body) => withToken("POST", path, body);
    const lookButton = { label: texts.look, act: () => location.reload(), isAside: true };

    const finish = async (user, name) => {
      try {
        await start(user, name, server, session, post);
      } catch (error) {
        // The server may have done it and only the answer got lost.
        const state = await withToken("GET", "v1/web/session").catch(() => undefined);
        if (state?.root && state.root !== user.root) {
          show({ title: texts.noUser, lines: [texts.startedElsewhere], buttons: [lookButton] });
          return undefined;
        }
        if (!state?.is_approved) return error instanceof Refused ? texts.startFailed : texts.offline;
      }
      // Has the user in it, and lasts longer.
      try {
        await renew();
      } catch {
        location.reload();
        return undefined;
      }
      hide();
      done();
      return undefined;
    };

    const checkKey = (user, name) =>
      show({
        title: texts.checkKey,
        lines: [
          texts.checkKeyWhy,
          field({
            label: texts.recoveryKey,
            button: texts.finish,
            act: (text) => (isKeyOf(text, user) ? finish(user, name) : texts.notTheKey),
          }),
        ],
        buttons: [{ label: texts.showAgain, act: () => showKey(user, name), isAside: true }],
      });

    const showKey = (user, name) => {
      const copy = button({
        label: texts.copy,
        act: async () => {
          await navigator.clipboard.writeText(user.recoveryKey);
          copy.textContent = texts.copied;
        },
      });
      show({
        title: texts.writeDown,
        lines: [texts.writeDownWhy, secret(user.recoveryKey), copy],
        buttons: [{ label: texts.written, act: () => checkKey(user, name) }],
      });
    };

    const begin = field({
      label: texts.name,
      button: texts.start,
      isShown: true,
      maxLength: 100,
      act: async (name) => {
        try {
          showKey(await makeUser(), name.trim());
        } catch (error) {
          if (error instanceof Unsupported) return texts.cannotMakeKey;
          throw error;
        }
      },
    });
    const mayStart = session.can_start;
    show({
      title: texts.noUser,
      lines: [texts.useApp, ...(mayStart ? [texts.startHere, begin] : [texts.cannotStart]), account],
      buttons: [
        ...(mayStart
          ? []
          : [
              { label: texts.openAccount, act: () => location.assign(`${server}account`) },
              { label: texts.logInAgain, act: goToLogin },
            ]),
        lookButton,
        leaveButton,
      ],
    });
  });

const waitForApproval = async (leave) => {
  const leaveButton = {
    label: texts.signOut,
    act: () => signOut(leave).catch(() => {}),
    isAside: true,
  };
  const account = `${texts.account} ${session.email}`;
  if (!session.user_id) {
    await startHere(account, leaveButton);
    return;
  }
  let wake;
  const recover = field({
    label: texts.recoveryKey,
    button: texts.approve,
    act: async (text) => {
      try {
        const post = (path, body) => withToken("POST", path, body);
        await approve(text, server, session, post);
        wake?.();
      } catch (error) {
        if (error instanceof WrongKey) return texts.wrongKey;
        if (error instanceof Unsupported) return texts.noCrypto;
        return error instanceof Refused ? texts.approveFailed : texts.offline;
      }
    },
  });
  show({
    title: texts.waiting,
    lines: [
      texts.waitingHow,
      code(session.confirmation_code),
      ...(session.is_delegated ? [] : [texts.delegation]),
      account,
      texts.noDevice,
      recover,
    ],
    buttons: [leaveButton],
  });
  for (;;) {
    await new Promise((resolve) => {
      wake = resolve;
      setTimeout(resolve, POLL);
    });
    try {
      if ((await withToken("GET", "v1/web/session")).is_approved) break;
    } catch (error) {
      if (error.loginRequired) {
        showSignedOut([texts.signedOutWhy]);
        return never;
      }
      // Without a connection it goes on waiting.
    }
  }
  // The approved login lasts longer, and so does its cookie.
  await renew();
  hide();
};

// Resolves once the browser may read the user's data. `leave` is called before
// the page goes elsewhere.
export const logIn = async (leave) => {
  await begin();
  if (!session.is_approved) await waitForApproval(leave);
  const login = {
    renew: async () => {
      try {
        return await renew();
      } catch (error) {
        if (error.loginRequired) {
          leave();
          showSignedOut([texts.signedOutWhy]);
        }
        throw error;
      }
    },
    signOut: () => signOut(leave),
  };
  return {
    server,
    token: session.access_token,
    user: session.user_id,
    root: session.root,
    email: session.email,
    login,
  };
};
