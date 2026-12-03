/// The dialect a ``Session`` reads: a ``base``, plus the features in
/// ``enable``, minus those in ``disable``.
///
/// ```swift
/// Profile.commonMark.enabling(.tables, .strikethrough)
/// Profile.core.disabling(.citations)
/// ```
///
/// A profile is a value: ``enabling(_:)`` and ``disabling(_:)`` return
/// another. One that names a feature on both lists, or leaves a feature on
/// without one it requires (``Feature/spans`` requires
/// ``Feature/attributes``), is refused when a session takes it, with a
/// ``MarkdownCoreError`` whose code is ``ErrorCode/invalidProfile``.
public struct Profile: Sendable, Hashable {
    /// A predefined profile, which a ``Profile`` starts from. The raw value
    /// is the base's code across the C ABI.
    public enum Base: UInt8, Sendable, Hashable {
        /// The Markdown Core dialect: every feature on.
        case core = 0
        /// Strict CommonMark 0.31.2: every feature off.
        case commonMark = 1
    }

    /// The predefined profile this one starts from.
    public let base: Base
    /// The features added to the base.
    public let enable: Set<Feature>
    /// The features removed from the base.
    public let disable: Set<Feature>

    /// The Markdown Core dialect.
    public static let core = Profile(base: .core, enable: [], disable: [])
    /// Strict CommonMark 0.31.2.
    public static let commonMark = Profile(base: .commonMark, enable: [], disable: [])

    /// This profile with `features` added to its base.
    public func enabling(_ features: Feature...) -> Profile {
        Profile(base: base, enable: enable.union(features), disable: disable)
    }

    /// This profile with `features` removed from its base.
    public func disabling(_ features: Feature...) -> Profile {
        Profile(base: base, enable: enable, disable: disable.union(features))
    }

    /// Runs `body` with the codes of ``enable`` and of ``disable``, as the C
    /// ABI reads them.
    func withCodes<Result>(
        _ body: (UnsafeBufferPointer<UInt16>, UnsafeBufferPointer<UInt16>) -> Result
    ) -> Result {
        let added = enable.map(\.rawValue).sorted()
        let removed = disable.map(\.rawValue).sorted()
        return added.withUnsafeBufferPointer { first in
            removed.withUnsafeBufferPointer { second in body(first, second) }
        }
    }
}

/// Why a ``Profile`` was refused.
public enum ProfileRefusal: Sendable, Hashable {
    /// `feature` is enabled and `absent`, which it requires, is not.
    case absentFeature(feature: Feature, absent: Feature)
    /// `feature` is both enabled and disabled.
    case contradictedFeature(feature: Feature)
    /// No feature has `code`.
    case unknownFeature(code: UInt16)
    /// No base has `code`.
    case unknownBase(code: UInt16)
}
