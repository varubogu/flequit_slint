// パスキーのボタン。ブラウザから受け取った応答を、フォームでそのまま送る。
"use strict";

const toBytes = (text) =>
  Uint8Array.from(atob(text.replace(/-/g, "+").replace(/_/g, "/")), (c) => c.charCodeAt(0));

const toText = (buffer) =>
  btoa(Array.from(new Uint8Array(buffer), (byte) => String.fromCharCode(byte)).join(""))
    .replace(/\+/g, "-")
    .replace(/\//g, "_")
    .replace(/=+$/, "");

const logIn = async (options) => {
  const publicKey = { ...options, challenge: toBytes(options.challenge) };
  const credential = await navigator.credentials.get({ publicKey });
  const { response } = credential;
  return {
    id: toText(credential.rawId),
    client_data: toText(response.clientDataJSON),
    authenticator_data: toText(response.authenticatorData),
    signature: toText(response.signature),
    user_handle: response.userHandle?.byteLength ? toText(response.userHandle) : null,
  };
};

const create = async (options) => {
  const publicKey = {
    ...options,
    challenge: toBytes(options.challenge),
    user: { ...options.user, id: toBytes(options.user.id) },
    excludeCredentials: options.excludeCredentials.map((known) => ({
      ...known,
      id: toBytes(known.id),
    })),
  };
  const credential = await navigator.credentials.create({ publicKey });
  const { response } = credential;
  return {
    id: toText(credential.rawId),
    client_data: toText(response.clientDataJSON),
    authenticator_data: toText(response.getAuthenticatorData()),
    public_key: toText(response.getPublicKey()),
  };
};

const use = async (form) => {
  const answer = await fetch(form.dataset.passkey, { method: "POST" });
  if (!answer.ok) throw new Error(`HTTP ${answer.status}`);
  const { data } = await answer.json();
  const credential = await (data.user ? create(data) : logIn(data));
  form.elements.credential.value = JSON.stringify(credential);
  form.submit();
};

if (window.PublicKeyCredential) {
  for (const form of document.querySelectorAll("form[data-passkey]")) {
    const button = form.querySelector("button");
    const problem = form.querySelector(".error");
    form.hidden = false;
    form.addEventListener("submit", async (event) => {
      event.preventDefault();
      button.disabled = true;
      problem.hidden = true;
      try {
        await use(form);
      } catch (error) {
        console.error(error);
        problem.hidden = false;
      } finally {
        button.disabled = false;
      }
    });
  }
}
