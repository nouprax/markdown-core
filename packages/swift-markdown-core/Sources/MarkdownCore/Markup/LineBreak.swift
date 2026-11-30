/// A hard line break — a backslash or two or more spaces before the line ending.
///
/// A leaf: it has no content, and its span is all there is to read.
public struct LineBreak: Markup {
    let record: LineBreakRecord

    /// The node's identifier within its document.
    public var id: MarkupID { record.id }
    /// Its range of the UTF-8 source; scopes are computed from it.
    public var span: Bounds { record.span }
    /// The explicit anchor, absent when none was attached.
    public var anchor: String? { record.anchor }
    /// Ordered classes and records, including duplicates.
    public var attributes: Attributes { record.attributes }
}

final class LineBreakRecord: MarkupRecord, @unchecked Sendable {
    override var markup: any Markup { LineBreak(record: self) }
}

extension LineBreak: RecordBacked {
    var base: MarkupRecord { record }
}
