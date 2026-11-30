/// Inline content with an authored attribute container.
public struct Span: Markup {
    let record: SpanRecord

    /// The node's identifier within its document.
    public var id: MarkupID { record.id }
    /// Its range of the UTF-8 source; scopes are computed from it.
    public var span: Bounds { record.span }
    /// The explicit anchor, absent when none was attached.
    public var anchor: String? { record.anchor }
    /// Ordered classes and records, including duplicates.
    public var attributes: Attributes { record.attributes }
    /// The inline content.
    public var content: MarkupCollection<any Markup> { record.collection(record.children.indices) }
}

final class SpanRecord: MarkupRecord, @unchecked Sendable {
    override var markup: any Markup { Span(record: self) }
}

extension Span: RecordBacked {
    var base: MarkupRecord { record }
}
