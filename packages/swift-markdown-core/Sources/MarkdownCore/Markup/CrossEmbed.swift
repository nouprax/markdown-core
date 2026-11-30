/// A workspace transclusion written as `![[...]]`.
public struct CrossEmbed: Markup {
    let record: CrossEmbedRecord

    /// The node's identifier within its document.
    public var id: MarkupID { record.id }
    /// Its range of the UTF-8 source; scopes are computed from it.
    public var span: Bounds { record.span }
    /// The declaration-side anchor, independent of the reference destination.
    public var anchor: String? { record.anchor }
    /// Ordered attached classes and records.
    public var attributes: Attributes { record.attributes }
    /// The raw workspace path and optional destination anchor.
    public var dest: Destination { record.dest }
    /// Raw prefix after a valid dimension suffix; nil when no separator was written.
    public var label: String? { record.label }
    /// Authored size, absent when no complete valid suffix was recognized.
    public var dimensions: Dimensions? { record.dimensions }
}

final class CrossEmbedRecord: MarkupRecord, @unchecked Sendable {
    let dest: Destination
    let label: String?
    let dimensions: Dimensions?

    init(_ fields: InheritedFields, dest: Destination, label: String?, dimensions: Dimensions?) {
        self.dest = dest
        self.label = label
        self.dimensions = dimensions
        super.init(fields, children: [])
    }

    override var markup: any Markup { CrossEmbed(record: self) }

    override func hasEqualFields(_ other: MarkupRecord) -> Bool {
        let other = unsafeDowncast(other, to: CrossEmbedRecord.self)
        return dest == other.dest && label == other.label && dimensions == other.dimensions
    }
}

extension CrossEmbed: RecordBacked {
    var base: MarkupRecord { record }
}
