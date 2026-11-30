/// An inline or leaf directive — `:name[label]{key=value}` or `::name[…]{…}`.
///
/// Requires the `directives` extension. There is no placement mode: an inline
/// directive is always embedded and a ``DirectiveBlock`` always standalone, so
/// the value was implied by the kind.
public struct Directive: Markup {
    let record: DirectiveRecord

    /// The node's identifier within its document.
    public var id: MarkupID { record.id }
    /// Its range of the UTF-8 source; scopes are computed from it.
    public var span: Bounds { record.span }
    /// The explicit anchor, absent when none was attached.
    public var anchor: String? { record.anchor }
    /// Ordered classes and records, including duplicates.
    public var attributes: Attributes { record.attributes }
    /// The directive's name, without its colons.
    public var name: String { record.name }
    /// The bracketed label, or `nil` when the source wrote none.
    public var label: DirectiveLabel? {
        record.children.first.map { DirectiveLabel(record: unsafeDowncast($0, to: DirectiveLabelRecord.self)) }
    }
}

/// Children: the label, when the source wrote one.
final class DirectiveRecord: MarkupRecord, @unchecked Sendable {
    let name: String

    init(_ fields: InheritedFields, name: String, label: DirectiveLabelRecord?) {
        let labels: [MarkupRecord] = label.map { [$0] } ?? []
        self.name = name
        super.init(fields, children: labels)
    }

    override var markup: any Markup { Directive(record: self) }

    override func hasEqualFields(_ other: MarkupRecord) -> Bool {
        name == unsafeDowncast(other, to: DirectiveRecord.self).name
    }
}

extension Directive: RecordBacked {
    var base: MarkupRecord { record }
}
