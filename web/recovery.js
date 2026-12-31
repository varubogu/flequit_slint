// What the recovery key does in a browser: it approves the browser, and it is
// made here by those who start without the app. The key stays here: the server
// gets signatures made with it (docs/ja/develop/design/data/web-app.md,
// "ログインと承認", "Web だけで始める").

const ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
// What comes before the 32 secret bytes in the PKCS #8 form of an Ed25519 key.
const PKCS8 = "302e020100300506032b657004220420";

export class WrongKey extends Error {}
export class Unsupported extends Error {}

const encoder = new TextEncoder();

const join = (...parts) => {
  const all = new Uint8Array(parts.reduce((length, part) => length + part.length, 0));
  let at = 0;
  for (const part of parts) {
    all.set(part, at);
    at += part.length;
  }
  return all;
};

const fromHex = (text) => Uint8Array.from(text.match(/../g), (pair) => parseInt(pair, 16));
const toHex = (bytes) => Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
const fromUuid = (id) => fromHex(id.replaceAll("-", ""));
const toBase64Url = (bytes) =>
  btoa(String.fromCharCode(...bytes)).replaceAll("+", "-").replaceAll("/", "_").replaceAll("=", "");
const fromBase64Url = (text) =>
  Uint8Array.from(atob(text.replaceAll("-", "+").replaceAll("_", "/")), (c) => c.charCodeAt(0));

// The 32 bytes of a key as people write it down: base32 in groups of four.
const decode = (text) => {
  const bytes = [];
  let buffer = 0;
  let bits = 0;
  for (const char of text.toUpperCase().replace(/[\s-]/g, "")) {
    const value = ALPHABET.indexOf(char);
    if (value < 0) throw new WrongKey();
    buffer = ((buffer << 5) | value) & 0xfff;
    bits += 5;
    if (bits >= 8) {
      bits -= 8;
      bytes.push((buffer >> bits) & 0xff);
    }
  }
  if (bytes.length !== 32) throw new WrongKey();
  return Uint8Array.from(bytes);
};

// The other way round, as the app writes it (`recovery_code` in
// crates/infrastructure/flequit-infrastructure/src/infrastructure_repositories/signing.rs).
const encode = (bytes) => {
  let text = "";
  let buffer = 0;
  let bits = 0;
  for (const byte of bytes) {
    buffer = ((buffer << 8) | byte) & 0xfff;
    bits += 8;
    while (bits >= 5) {
      bits -= 5;
      text += ALPHABET[(buffer >> bits) & 31];
    }
  }
  if (bits > 0) text += ALPHABET[(buffer << (5 - bits)) & 31];
  return text.match(/.{1,4}/g).join("-");
};

const idOf = async (publicKey) =>
  toHex(new Uint8Array(await crypto.subtle.digest("SHA-256", publicKey)));
const signerOf = (key) => async (bytes) =>
  new Uint8Array(await crypto.subtle.sign("Ed25519", key, bytes));
const publicKeyOf = async (key) => fromBase64Url((await crypto.subtle.exportKey("jwk", key)).x);

// The signer behind `text`, if it is the recovery key of `root`.
const open = async (text, root) => {
  const secret = decode(text);
  let key;
  let publicKey;
  try {
    key = await crypto.subtle.importKey("pkcs8", join(fromHex(PKCS8), secret), "Ed25519", true, [
      "sign",
    ]);
    publicKey = await publicKeyOf(key);
  } catch (error) {
    throw new Unsupported(String(error));
  }
  if ((await idOf(publicKey)) !== root) throw new WrongKey();
  return signerOf(key);
};

// The entry of the key list, signed by the recovery key, that adds a key
// (crates/infrastructure/flequit-infrastructure-automerge/src/signatures/key_list.rs).
const ROLES = { server: 0x02, recovery: 0x03 };
const add = async (sign, user, root, role, publicKey) => {
  const sig = await sign(
    join(
      encoder.encode("flequit/key-entry/v1\0"),
      Uint8Array.of(0x01), // add
      fromUuid(user),
      Uint8Array.of(ROLES[role]),
      fromHex(publicKey),
      fromHex(root),
    ),
  );
  return {
    op: "add",
    v: 1,
    role,
    user,
    public_key: publicKey,
    by: root,
    sig: toBase64Url(sig),
  };
};

// Shows the server that the login and the recovery key are in the same hands.
const prove = async (sign, server, state, nonce) => {
  const address = encoder.encode(server);
  const length = new Uint8Array(4);
  new DataView(length.buffer).setUint32(0, address.length);
  const signature = await sign(
    join(
      encoder.encode("flequit/browser-approval/v1\0"),
      length,
      address,
      fromUuid(state.session_id),
      fromHex(nonce),
    ),
  );
  return toBase64Url(signature);
};

// Approves the browser in `state` (what the server says about the login).
// `post(path, body)` sends a request and gives the answer.
export const approve = async (text, server, state, post) => {
  const sign = await open(text, state.root);
  const { nonce, key } = await post("v1/web/recovery/challenge", {});
  await post("v1/web/recovery", {
    nonce,
    signature: await prove(sign, server, state, nonce),
    entry: key ? await add(sign, state.user_id, state.root, "server", key) : null,
  });
};

// A new user and the recovery key they begin with. Nobody else knows them yet.
export const makeUser = async () => {
  try {
    const { privateKey } = await crypto.subtle.generateKey("Ed25519", true, ["sign", "verify"]);
    const publicKey = await publicKeyOf(privateKey);
    const secret = new Uint8Array(await crypto.subtle.exportKey("pkcs8", privateKey)).slice(-32);
    return {
      id: crypto.randomUUID(),
      root: await idOf(publicKey),
      publicKey: toHex(publicKey),
      sign: signerOf(privateKey),
      recoveryKey: encode(secret),
    };
  } catch (error) {
    throw new Unsupported(String(error));
  }
};

// Whether `text` is the recovery key of `user`, however it is spaced.
export const isKeyOf = (text, user) => {
  try {
    return encode(decode(text)) === user.recoveryKey;
  } catch (error) {
    if (error instanceof WrongKey) return false;
    throw error;
  }
};

// Starts as `user` with the login in `state`. The server then signs the changes
// made in browsers.
export const start = async (user, name, server, state, post) => {
  const { nonce, key } = await post("v1/web/start/challenge", {});
  await post("v1/web/start", {
    nonce,
    signature: await prove(user.sign, server, state, nonce),
    display_name: name,
    root: await add(user.sign, user.id, user.root, "recovery", user.publicKey),
    entry: await add(user.sign, user.id, user.root, "server", key),
  });
};
