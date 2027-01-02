export interface ParsedEvidenceCitation {
  readonly kind: "evidence";
  readonly raw: string;
  readonly evidenceId: string;
  readonly label: string;
}

export interface ParsedDocumentCitation {
  readonly kind: "document";
  readonly raw: string;
  readonly documentId: string;
  readonly pageOrRow: number;
  readonly locatorPrefix: "p" | "r";
  readonly citationId: string;
  readonly label: string;
}

export type ParsedCitation = ParsedEvidenceCitation | ParsedDocumentCitation;

/**
 * Matches inline research citations in non-code prose:
 * - Bracketed or bare evidence IDs: `[ev_sec_10q_01]` / `ev_fred_cpi`
 * - Document locators: `[doc_abc123#p14]`, `doc_abc123#r3`, `doc_abc123 p.14`, `doc_abc123 r.3`
 */
const CITATION_TOKEN_RE =
  /\[(?:(doc_[a-z0-9][a-z0-9_.-]*)(?:#([pr])([1-9][0-9]*)|[ \t]+([pr])\.([1-9][0-9]*))|(ev_[a-z0-9][a-z0-9_.-]*))\]|\b(?:(doc_[a-z0-9][a-z0-9_.-]*)(?:#([pr])([1-9][0-9]*)|[ \t]+([pr])\.([1-9][0-9]*))|(ev_[a-z0-9][a-z0-9_.-]*))\b/g;

const SINGLE_CITATION_RE =
  /^(doc_[a-z0-9][a-z0-9_.-]*)(?:#([pr])([1-9][0-9]*)|[ \t]+([pr])\.([1-9][0-9]*))$/;

export function parseDocumentCitationString(raw: string): ParsedDocumentCitation | null {
  const trimmed = raw.trim().replace(/^\[|\]$/g, "");
  const match = SINGLE_CITATION_RE.exec(trimmed);
  if (!match) return null;
  const documentId = match[1];
  const prefix = (match[2] ?? match[4]) as "p" | "r" | undefined;
  const numRaw = match[3] ?? match[5];
  if (!documentId || !prefix || !numRaw) return null;
  const pageOrRow = Number.parseInt(numRaw, 10);
  if (!Number.isSafeInteger(pageOrRow) || pageOrRow < 1) return null;
  const citationId = `${documentId}#${prefix}${pageOrRow}`;
  return {
    kind: "document",
    raw: trimmed,
    documentId,
    pageOrRow,
    locatorPrefix: prefix,
    citationId,
    label: `${documentId} ${prefix}.${pageOrRow}`,
  };
}

export function splitInlineCitations(text: string): ReadonlyArray<string | ParsedCitation> {
  CITATION_TOKEN_RE.lastIndex = 0;
  const result: Array<string | ParsedCitation> = [];
  let lastIndex = 0;
  let match: RegExpExecArray | null = null;
  while ((match = CITATION_TOKEN_RE.exec(text)) !== null) {
    if (match.index > lastIndex) {
      result.push(text.slice(lastIndex, match.index));
    }
    const raw = match[0];
    const docId = match[1] ?? match[7];
    const docPrefix = (match[2] ?? match[4] ?? match[8] ?? match[10]) as
      | "p"
      | "r"
      | undefined;
    const docNumRaw = match[3] ?? match[5] ?? match[9] ?? match[11];
    const evId = match[6] ?? match[12];
    if (docId && docPrefix && docNumRaw) {
      const pageOrRow = Number.parseInt(docNumRaw, 10);
      if (Number.isSafeInteger(pageOrRow) && pageOrRow >= 1) {
        const citationId = `${docId}#${docPrefix}${pageOrRow}`;
        result.push({
          kind: "document",
          raw: citationId,
          documentId: docId,
          pageOrRow,
          locatorPrefix: docPrefix,
          citationId,
          label: `${docId} ${docPrefix}.${pageOrRow}`,
        });
      } else {
        result.push(raw);
      }
    } else if (evId) {
      result.push({
        kind: "evidence",
        raw: evId,
        evidenceId: evId,
        label: evId,
      });
    } else {
      result.push(raw);
    }
    lastIndex = match.index + raw.length;
  }
  if (lastIndex === 0) {
    return [text];
  }
  if (lastIndex < text.length) {
    result.push(text.slice(lastIndex));
  }
  return result;
}
