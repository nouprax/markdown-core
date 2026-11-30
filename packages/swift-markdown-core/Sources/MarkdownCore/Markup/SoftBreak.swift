/// A line ending inside a paragraph that the author did not force.
///
/// A leaf: it has no content, and its span is all there is to read.
public struct SoftBreak: Markup {
    let record: SoftBreakRecord

    /// The node's identifier within its document.
    public var id: MarkupID { record.id }
    /// Its range of the UTF-8 source; scopes are computed from it.
    public var span: Bounds { record.span }
    /// The explicit anchor, absent when none was attached.
    public var anchor: String? { record.anchor }
    /// Ordered classes and records, including duplicates.
    public var attributes: Attributes { record.attributes }
}

final class SoftBreakRecord: MarkupRecord, @unchecked Sendable {
    override var markup: any Markup { SoftBreak(record: self) }
}

extension SoftBreak: RecordBacked {
    var base: MarkupRecord { record }
}
