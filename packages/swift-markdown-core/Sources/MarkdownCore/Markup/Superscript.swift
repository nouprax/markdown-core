/// Superscript inline content delimited by `^`.
public struct Superscript: Markup {
    let record: SuperscriptRecord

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

final class SuperscriptRecord: MarkupRecord, @unchecked Sendable {
    override var markup: any Markup { Superscript(record: self) }
}

extension Superscript: RecordBacked {
    var base: MarkupRecord { record }
}
