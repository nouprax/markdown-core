import type { Feature } from "../feature.js";

/**
 * Why a public call failed. Each is the C `markdown_core_status` of the same
 * name:
 * - `"allocationFailed"`: the parse could not allocate, or the source exceeds
 *   the engine's capacity;
 * - `"outOfBounds"`: an argument is outside the range the call reads, such as
 *   a source too short for the node, an edit offset outside the document or
 *   splitting a scalar, or a position whose line or column is below 1;
 * - `"kindMismatch"`: a value is not of the kind the call reads; no call of
 *   this binding reads a kind the tree has not already typed, so none reports
 *   it;
 * - `"staleRevision"`: `baseRevision` passed to `Session.applyEdits` does not
 *   match the session's current committed revision;
 * - `"invalidEdit"`: edits in a single `Session.applyEdits` batch overlap or
 *   violate boundary ordering;
 * - `"sessionClosed"`: a method was called on a `Session` after `close()`, or
 *   on a `Snapshot` after its `close()`;
 * - `"invalidProfile"`: a `Profile` was refused; the error's `refusal` says
 *   why.
 */
export type ErrorCode =
    | "allocationFailed"
    | "outOfBounds"
    | "kindMismatch"
    | "staleRevision"
    | "invalidEdit"
    | "sessionClosed"
    | "invalidProfile";

/**
 * Why a `Profile` was refused:
 * - `"absentFeature"`: `feature` is enabled and `absent`, which it requires,
 *   is not;
 * - `"contradictedFeature"`: `feature` is both enabled and disabled;
 * - `"unknownFeature"`: no feature has the code `code`;
 * - `"unknownBase"`: no base has the code `code`.
 */
export type ProfileRefusal =
    | { readonly kind: "absentFeature"; readonly feature: Feature; readonly absent: Feature }
    | { readonly kind: "contradictedFeature"; readonly feature: Feature }
    | { readonly kind: "unknownFeature"; readonly code: number }
    | { readonly kind: "unknownBase"; readonly code: number };

/** The one error every public call of the library throws, carrying its code. */
export class MarkdownCoreError extends Error {
    readonly code: ErrorCode;
    /** Why the profile was refused, for `"invalidProfile"`; otherwise `null`. */
    readonly refusal: ProfileRefusal | null;

    constructor(code: ErrorCode, refusal: ProfileRefusal | null = null) {
        super(code);
        this.name = "MarkdownCoreError";
        this.code = code;
        this.refusal = refusal;
    }
}
