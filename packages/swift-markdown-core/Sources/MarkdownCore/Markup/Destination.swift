/// The target of a ``Link``, ``Embed`` or ``Reference``: a tagged value, not
/// a node, so it has no id, no span and no children, and a branch's fields
/// exist only in that branch.
public enum Destination: Sendable, Hashable {
    /// The complete semantic destination the inherited grammar produced: the
    /// bytes between angle brackets or the bare destination, with backslash
    /// escapes and character references decoded and no percent-encoding,
    /// normalization, or resolution. `[a]()` and `[a](<>)` wrote one and wrote
    /// nothing in it, so they answer `.url("")`. A direct link or image and
    /// every reference definition own this branch.
    case url(String)
    /// The workspace address a cross link produces: a path that may be empty
    /// when an anchor addresses the current document, and the anchor or `nil`.
    case cross(path: String, anchor: String?)
    /// The normalized label a reference occurrence — `[t][l]`, `[l][]` or
    /// `[l]` — names. ``Document/reference(for:)`` finds the node it resolves
    /// to.
    case reference(label: String)
}

