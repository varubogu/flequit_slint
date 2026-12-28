// Approving this browser with the recovery key. The key stays here: the server
// gets signatures made with it (docs/ja/develop/design/data/web-app.md,
// "ログインと承認").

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

// The signer behind `text`, if it is the recovery key of `root`.
const open = async (text, root) => {
  const secret = decode(text);
  let key;
  let publicKey;
  try {
    key = await crypto.subtle.importKey("pkcs8", join(fromHex(PKCS8), secret), "Ed25519", true, [
      "sign",
    ]);
    publicKey = fromBase64Url((await crypto.subtle.exportKey("jwk", key)).x);
  } catch (error) {
    throw new Unsupported(String(error));
  }
  const id = new Uint8Array(await crypto.subtle.digest("SHA-256", publicKey));
  if (toHex(id) !== root) throw new WrongKey();
  return async (bytes) => new Uint8Array(await crypto.subtle.sign("Ed25519", key, bytes));
};

// The entry of the key list that lets the server sign for the user
// (crates/flequit-infrastructure-automerge/src/signatures/key_list.rs).
const delegate = async (sign, user, root, serverKey) => {
  const sig = await sign(
    join(
      encoder.encode("flequit/key-entry/v1\0"),
      Uint8Array.of(0x01), // add
      fromUuid(user),
      Uint8Array.of(0x02), // the role: server
      fromHex(serverKey),
      fromHex(root),
    ),
  );
  return {
    op: "add",
    v: 1,
    role: "server",
    user,
    public_key: serverKey,
    by: root,
    sig: toBase64Url(sig),
  };
};

// Approves the browser in `state` (what the server says about the login).
// `post(path, body)` sends a request and gives the answer.
export const approve = async (text, server, state, post) => {
  const sign = await open(text, state.root);
  const { nonce, key } = await post("v1/web/recovery/challenge", {});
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
  await post("v1/web/recovery", {
    nonce,
    signature: toBase64Url(signature),
    entry: key ? await delegate(sign, state.user_id, state.root, key) : null,
  });
};
