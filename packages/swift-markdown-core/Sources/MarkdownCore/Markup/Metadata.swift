/// A leaf Markup node containing ten optional metadata values.
public struct Metadata: Markup {
    let record: MetadataRecord

    /// The `name` field, absent when not authored successfully.
    public var name: MetadataValue? { record.name }
    /// The `title` field, absent when not authored successfully.
    public var title: MetadataValue? { record.title }
    /// The `subtitle` field, absent when not authored successfully.
    public var subtitle: MetadataValue? { record.subtitle }
    /// The `time` field, absent when not authored successfully.
    public var time: MetadataValue? { record.time }
    /// The `date` field, absent when not authored successfully.
    public var date: MetadataValue? { record.date }
    /// The `authors` field, absent when not authored successfully.
    public var authors: MetadataValue? { record.authors }
    /// The `keywords` field, absent when not authored successfully.
    public var keywords: MetadataValue? { record.keywords }
    /// The `abstract` field, absent when not authored successfully.
    public var abstract: MetadataValue? { record.abstract }
    /// The `state` field, absent when not authored successfully.
    public var state: MetadataValue? { record.state }
    /// The `comment` field, absent when not authored successfully.
    public var comment: MetadataValue? { record.comment }
    /// The node's identifier within its document.
    public var id: MarkupID { record.id }
    /// Its range of the UTF-8 source; scopes are computed from it.
    public var span: Bounds { record.span }
    /// The optional anchor attached to this node.
    public var anchor: String? { record.anchor }
    /// The ordered attributes attached to this node.
    public var attributes: Attributes { record.attributes }
}

final class MetadataRecord: MarkupRecord, @unchecked Sendable {
    let name: MetadataValue?
    let title: MetadataValue?
    let subtitle: MetadataValue?
    let time: MetadataValue?
    let date: MetadataValue?
    let authors: MetadataValue?
    let keywords: MetadataValue?
    let abstract: MetadataValue?
    let state: MetadataValue?
    let comment: MetadataValue?

    init(
        _ fields: InheritedFields,
        name: MetadataValue? = nil,
        title: MetadataValue? = nil,
        subtitle: MetadataValue? = nil,
        time: MetadataValue? = nil,
        date: MetadataValue? = nil,
        authors: MetadataValue? = nil,
        keywords: MetadataValue? = nil,
        abstract: MetadataValue? = nil,
        state: MetadataValue? = nil,
        comment: MetadataValue? = nil
    ) {
        self.name = name
        self.title = title
        self.subtitle = subtitle
        self.time = time
        self.date = date
        self.authors = authors
        self.keywords = keywords
        self.abstract = abstract
        self.state = state
        self.comment = comment
        super.init(fields, children: [])
    }

    override var markup: any Markup { Metadata(record: self) }

    /// The ten fields in contract order.
    var values: [MetadataValue?] { [name, title, subtitle, time, date, authors, keywords, abstract, state, comment] }

    override func hasEqualFields(_ other: MarkupRecord) -> Bool {
        values == unsafeDowncast(other, to: MetadataRecord.self).values
    }
}

extension Metadata: RecordBacked {
    var base: MarkupRecord { record }
}

/// A scalar or an ordered list; an empty list is distinct from null.
public enum MetadataValue: Sendable, Hashable {
    /// One typed scalar.
    case scalar(MetadataScalar)
    /// An ordered sequence of list members.
    case list([MetadataListItem])
}
/// A Properties scalar, retaining decimal numbers as exact text.
public enum MetadataScalar: Sendable, Hashable {
    /// An explicitly null scalar.
    case null
    /// A boolean scalar.
    case bool(Bool)
    /// Exact decimal text, without floating-point conversion.
    case number(String)
    /// Text, including an explicitly empty string.
    case text(String)
}
/// A Properties list member: exact decimal text or text.
public enum MetadataListItem: Sendable, Hashable {
    /// Exact decimal text, without floating-point conversion.
    case number(String)
    /// Text, including an explicitly empty string.
    case text(String)
}

