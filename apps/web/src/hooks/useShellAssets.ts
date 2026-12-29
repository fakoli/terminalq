import { useEffect, useState } from "react";

export interface ShellAssetFailure {
  readonly kind: "font" | "asset";
  readonly name: string;
  readonly detail: string;
}

export interface ShellAssetState {
  readonly status: "ready" | "degraded";
  readonly failures: readonly ShellAssetFailure[];
}

const REQUIRED_FONT_FAMILIES: readonly string[] = ["Lato", "Spectral", "Archivo", "Azeret Mono"];
const REQUIRED_FONT_FAMILY_SET: ReadonlySet<string> = new Set(
  REQUIRED_FONT_FAMILIES.map((family) => family.toLowerCase()),
);
const SHELL_LINK_RELS: ReadonlySet<string> = new Set([
  "stylesheet",
  "preload",
  "modulepreload",
]);

const READY_ASSET_STATE: ShellAssetState = {
  status: "ready",
  failures: [],
};

function cleanFamilyName(raw: string): string {
  return raw.replaceAll(/^['"]+|['"]+$/g, "").trim();
}

function isRequiredFontFamily(raw: string): boolean {
  return REQUIRED_FONT_FAMILY_SET.has(cleanFamilyName(raw).toLowerCase());
}

function isShellLinkRel(rel: string): boolean {
  return rel
    .toLowerCase()
    .split(/\s+/)
    .filter(Boolean)
    .some((token) => SHELL_LINK_RELS.has(token));
}

function safeAssetLabel(raw: string): string {
  const withoutQuery = raw.split(/[?#]/, 1)[0] ?? raw;
  const trimmed = withoutQuery.trim();
  if (!trimmed) {
    return "shell asset";
  }
  const segments = trimmed.split("/").filter(Boolean);
  return segments.at(-1) ?? "shell asset";
}

function appendFailure(
  current: ShellAssetState,
  next: ShellAssetFailure,
): ShellAssetState {
  const exists = current.failures.some(
    (entry) => entry.kind === next.kind && entry.name === next.name,
  );
  if (exists) {
    return current;
  }
  return {
    status: "degraded",
    failures: [...current.failures, next],
  };
}

function collectErroredFontFamilies(fontSet: FontFaceSet): string[] {
  const failed = new Set<string>();
  if (typeof fontSet.forEach === "function") {
    fontSet.forEach((face) => {
      const normalized = cleanFamilyName(face.family);
      if (face.status === "error" && isRequiredFontFamily(normalized)) {
        failed.add(normalized);
      }
    });
  }
  return [...failed];
}

export function useShellAssets(): ShellAssetState {
  const [state, setState] = useState<ShellAssetState>(READY_ASSET_STATE);

  useEffect(() => {
    let active = true;

    const recordFailure = (failure: ShellAssetFailure) => {
      if (!active) {
        return;
      }
      setState((previous) => appendFailure(previous, failure));
    };

    const handleResourceError = (event: Event) => {
      const target = event.target;
      if (target instanceof HTMLLinkElement) {
        const rel = target.getAttribute("rel") ?? target.rel ?? "";
        if (!isShellLinkRel(rel)) {
          return;
        }
        const href = target.getAttribute("href") ?? target.href;
        recordFailure({
          kind: "asset",
          name: safeAssetLabel(href),
          detail: "Stylesheet or preloaded shell asset failed to load.",
        });
      } else if (target instanceof HTMLScriptElement) {
        const src = target.getAttribute("src") ?? target.src;
        recordFailure({
          kind: "asset",
          name: safeAssetLabel(src),
          detail: "Shell script asset failed to load.",
        });
      } else if (target instanceof HTMLImageElement) {
        const src = target.getAttribute("src") ?? target.src;
        recordFailure({
          kind: "asset",
          name: safeAssetLabel(src),
          detail: "Shell image asset failed to load.",
        });
      }
    };

    const win = typeof window !== "undefined" ? window : undefined;
    win?.addEventListener("error", handleResourceError, true);

    const fontSet = typeof document !== "undefined" ? document.fonts : undefined;
    const handleFontError = (event: Event) => {
      const fontEvent = event as Event & { fontfaces?: readonly FontFace[] };
      const faces = fontEvent.fontfaces ?? [];
      if (faces.length === 0) {
        recordFailure({
          kind: "font",
          name: "Night Wire typography",
          detail: "Self-hosted webfont asset failed to load; system fallback typography is active.",
        });
        return;
      }
      for (const face of faces) {
        const family = cleanFamilyName(face.family);
        if (!family || !isRequiredFontFamily(family)) {
          continue;
        }
        recordFailure({
          kind: "font",
          name: family,
          detail: "Self-hosted webfont failed to load; system fallback typography is active.",
        });
      }
    };

    if (fontSet) {
      if (typeof fontSet.addEventListener === "function") {
        fontSet.addEventListener("loadingerror", handleFontError);
      }

      const inspectFonts = () => {
        for (const family of collectErroredFontFamilies(fontSet)) {
          recordFailure({
            kind: "font",
            name: family,
            detail: "Self-hosted webfont failed to load; system fallback typography is active.",
          });
        }
      };

      inspectFonts();

      if (fontSet.ready && typeof fontSet.ready.then === "function") {
        void fontSet.ready.then(
          () => {
            inspectFonts();
          },
          () => {
            recordFailure({
              kind: "font",
              name: REQUIRED_FONT_FAMILIES.join(", "),
              detail: "Self-hosted webfonts failed to initialize; system fallback typography is active.",
            });
          },
        );
      }
    }

    return () => {
      active = false;
      win?.removeEventListener("error", handleResourceError, true);
      if (fontSet && typeof fontSet.removeEventListener === "function") {
        fontSet.removeEventListener("loadingerror", handleFontError);
      }
    };
  }, []);

  return state;
}
