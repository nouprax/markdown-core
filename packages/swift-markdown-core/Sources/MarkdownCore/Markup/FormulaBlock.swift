/// A standalone formula. Requires the `formula` extension.
public struct FormulaBlock: Markup {
    let record: FormulaBlockRecord

    /// The node's identifier within its document.
    public var id: MarkupID { record.id }
    /// Its range of the UTF-8 source; scopes are computed from it.
    public var span: Bounds { record.span }
    /// The explicit anchor, absent when none was attached.
    public var anchor: String? { record.anchor }
    /// Ordered classes and records, including duplicates.
    public var attributes: Attributes { record.attributes }
    /// The formula's body. Its delimiters or fence are in no literal.
    public var literal: String { record.literal }
}

final class FormulaBlockRecord: MarkupRecord, @unchecked Sendable {
    let literal: String

    init(_ fields: InheritedFields, literal: String) {
        self.literal = literal
        super.init(fields, children: [])
    }

    override var markup: any Markup { FormulaBlock(record: self) }

    override func hasEqualFields(_ other: MarkupRecord) -> Bool {
        literal == unsafeDowncast(other, to: FormulaBlockRecord.self).literal
    }
}

extension FormulaBlock: RecordBacked {
    var base: MarkupRecord { record }
}
