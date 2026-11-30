import type { Attributes } from "./attributes.js";
import type { Bounds } from "./values.js";

export interface MarkupBase<Kind extends string> {
    readonly kind: Kind;
    /** Unique within the document across every owned relation, and numbered
     * from 1 in canonical walk order by a parse. Always below 2^53, so it is
     * an exact number, usable directly as a list key. */
    readonly id: number;
    /** Its range of the UTF-8 source; scopes are computed from it. */
    readonly span: Bounds;
    readonly anchor: string | null;
    readonly attributes: Attributes;
}
