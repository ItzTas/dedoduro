"use strict";

const decode = (text) => {
  const base64 = text.replace(/-/g, "+").replace(/_/g, "/");
  const padded = base64.padEnd(Math.ceil(base64.length / 4) * 4, "=");
  return Uint8Array.from(atob(padded), (character) => character.charCodeAt(0));
};

const encode = (buffer) => {
  const bytes = new Uint8Array(buffer);
  let text = "";
  bytes.forEach((byte) => {
    text += String.fromCharCode(byte);
  });
  return btoa(text).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
};

const post = async (url, body) => {
  const response = await fetch(url, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  const answer = await response.json();
  if (!response.ok) {
    throw new Error(answer.error);
  }
  return answer;
};

const register = async (button) => {
  const code = button.dataset.code;
  const options = await post(button.dataset.start, { code });
  const publicKey = options.publicKey;
  publicKey.challenge = decode(publicKey.challenge);
  publicKey.user.id = decode(publicKey.user.id);
  (publicKey.excludeCredentials || []).forEach((credential) => {
    credential.id = decode(credential.id);
  });
  const credential = await navigator.credentials.create({ publicKey });
  return post(button.dataset.finish, {
    code,
    label: document.getElementById("label").value,
    credential: {
      id: credential.id,
      rawId: encode(credential.rawId),
      type: credential.type,
      response: {
        attestationObject: encode(credential.response.attestationObject),
        clientDataJSON: encode(credential.response.clientDataJSON),
      },
      extensions: credential.getClientExtensionResults(),
    },
  });
};

const confirm = async (button) => {
  const options = await post(button.dataset.start, {});
  const publicKey = options.publicKey;
  publicKey.challenge = decode(publicKey.challenge);
  (publicKey.allowCredentials || []).forEach((credential) => {
    credential.id = decode(credential.id);
  });
  const credential = await navigator.credentials.get({ publicKey });
  const userHandle = credential.response.userHandle;
  return post(button.dataset.finish, {
    id: credential.id,
    rawId: encode(credential.rawId),
    type: credential.type,
    response: {
      authenticatorData: encode(credential.response.authenticatorData),
      clientDataJSON: encode(credential.response.clientDataJSON),
      signature: encode(credential.response.signature),
      userHandle: userHandle ? encode(userHandle) : null,
    },
    extensions: credential.getClientExtensionResults(),
  });
};

const signIn = async (button) => {
  const answer = await confirm(button);
  location.assign(answer.redirect);
  return answer;
};

const decline = (button) => post(button.dataset.start, {});

const follow = async (button) => {
  const answer = await post(button.dataset.start, {});
  location.assign(answer.redirect);
  return answer;
};

const oidc = async (button) => {
  await follow(button);
  return { message: "Going to the sign-in provider..." };
};

const ceremonies = {
  register,
  confirm,
  decline,
  "sign-in": signIn,
  deny: follow,
  oidc,
};

const waiting = {
  register: "Waiting for the passkey...",
  confirm: "Waiting for the passkey...",
  decline: "Declining...",
  "sign-in": "Waiting for the passkey...",
  deny: "Denying...",
  oidc: "Contacting the sign-in provider...",
};

const buttons = document.querySelectorAll("button[data-ceremony]");

window.addEventListener("pageshow", (event) => {
  if (!event.persisted) {
    return;
  }
  buttons.forEach((button) => {
    button.disabled = false;
  });
  document.getElementById("status").textContent = "";
});

buttons.forEach((button) => {
  button.addEventListener("click", async () => {
    const status = document.getElementById("status");
    button.disabled = true;
    status.textContent = waiting[button.dataset.ceremony];
    try {
      const answer = await ceremonies[button.dataset.ceremony](button);
      buttons.forEach((each) => {
        each.disabled = true;
      });
      status.textContent = answer.message ?? "Going back to the app...";
    } catch (error) {
      status.textContent = error instanceof Error ? error.message : String(error);
      button.disabled = false;
    }
  });
});
