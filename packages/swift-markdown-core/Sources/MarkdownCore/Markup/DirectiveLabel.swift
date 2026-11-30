/// A directive's bracketed label. Its span covers the brackets, so a label
/// written empty is still a place in the source.
public struct DirectiveLabel: Markup {
    let record: DirectiveLabelRecord

    /// The node's identifier within its document.
    public var id: MarkupID { record.id }
    /// Its range of the UTF-8 source; scopes are computed from it.
    public var span: Bounds { record.span }
    /// The explicit anchor, absent when none was attached.
    public var anchor: String? { record.anchor }
    /// Ordered classes and records, including duplicates.
    public var attributes: Attributes { record.attributes }
    /// The label's inline content.
    public var content: MarkupCollection<any Markup> { record.collection(record.children.indices) }
}

final class DirectiveLabelRecord: MarkupRecord, @unchecked Sendable {
    override var markup: any Markup { DirectiveLabel(record: self) }
}

extension DirectiveLabel: RecordBacked {
    var base: MarkupRecord { record }
}
