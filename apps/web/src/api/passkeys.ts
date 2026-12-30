import { ApiPayloadError } from "./client";
import type { components } from "./schema";

type Data = components["schemas"];

export function passkeyAccess(site?: Data["PasskeySite"]) {
  const https = location.protocol === "https:";
  const localhost = location.protocol === "http:" && location.hostname === "localhost";
  const correctSite = (site === "https" && https) || (site === "localhost" && localhost);
  const canUsePasskeys = correctSite && window.isSecureContext &&
    typeof PublicKeyCredential !== "undefined" && !!navigator.credentials?.create && !!navigator.credentials?.get;
  let local: string | null = null;
  if (site === "localhost" && location.protocol === "http:" && ["127.0.0.1", "[::1]"].includes(location.hostname)) {
    const address = new URL(location.origin);
    address.hostname = "localhost";
    local = address.href;
  }
  const passkeyNotice = site === "https" && !https ? "Open the workspace at its HTTPS address to use passkeys." :
    site === "disabled" ? "Passkeys are turned off for this workspace." : null;
  return { canUsePasskeys, local, passkeyNotice };
}

function bytes(encoded: string) {
  return Uint8Array.from(atob(encoded.replace(/-/g, "+").replace(/_/g, "/")), (c) => c.charCodeAt(0));
}

function encode(buffer: ArrayBuffer) {
  return btoa(String.fromCharCode(...new Uint8Array(buffer)))
    .replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

export async function createDevicePasskey(options: Data["PasskeyCreation"], signal: AbortSignal): Promise<Data["PasskeyAttestation"]> {
  const created = await navigator.credentials.create({
    signal,
    publicKey: {
      challenge: bytes(options.challenge), rp: { id: options.rp_id, name: "TerminalQ" },
      user: { id: bytes(options.user_handle), name: options.username, displayName: options.display_name },
      pubKeyCredParams: options.algorithms.map((alg) => ({ type: "public-key", alg })),
      excludeCredentials: options.exclude_ids.map((id) => ({ type: "public-key", id: bytes(id) })),
      authenticatorSelection: { userVerification: "required", residentKey: "required", requireResidentKey: true },
      timeout: 90_000, attestation: "none", extensions: { credProps: true },
    },
  });
  if (!(created instanceof PublicKeyCredential) || !(created.response instanceof AuthenticatorAttestationResponse) ||
      created.getClientExtensionResults().credProps?.rk === false) throw new ApiPayloadError();
  return {
    flow_id: options.flow_id, id: encode(created.rawId),
    client_data: encode(created.response.clientDataJSON),
    attestation_object: encode(created.response.attestationObject),
  };
}

export async function useDevicePasskey(options: Data["PasskeyChallenge"], signal: AbortSignal): Promise<Data["PasskeyAssertion"]> {
  const signed = await navigator.credentials.get({
    signal,
    publicKey: {
      challenge: bytes(options.challenge), rpId: options.rp_id,
      timeout: 90_000, userVerification: "required",
    },
  });
  if (!(signed instanceof PublicKeyCredential) || !(signed.response instanceof AuthenticatorAssertionResponse) ||
      !signed.response.userHandle) throw new ApiPayloadError();
  return {
    flow_id: options.flow_id, id: encode(signed.rawId),
    client_data: encode(signed.response.clientDataJSON),
    authenticator_data: encode(signed.response.authenticatorData),
    signature: encode(signed.response.signature), user_handle: encode(signed.response.userHandle),
  };
}
