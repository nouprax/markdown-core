/// An ordered, nonempty list of term/body associations.
public struct DefinitionList: Markup {
    let record: DefinitionListRecord

    /// The node's identifier within its document.
    public var id: MarkupID { record.id }
    /// Its range of the UTF-8 source; scopes are computed from it.
    public var span: Bounds { record.span }
    /// The explicit anchor, absent when none was attached.
    public var anchor: String? { record.anchor }
    /// Ordered classes and records, including duplicates.
    public var attributes: Attributes { record.attributes }
    /// The nonempty ordered collection of term/body associations.
    public var definitions: MarkupCollection<Definition> { record.collection(record.children.indices) }
}

final class DefinitionListRecord: MarkupRecord, @unchecked Sendable {
    override var markup: any Markup { DefinitionList(record: self) }
}

extension DefinitionList: RecordBacked {
    var base: MarkupRecord { record }
}
