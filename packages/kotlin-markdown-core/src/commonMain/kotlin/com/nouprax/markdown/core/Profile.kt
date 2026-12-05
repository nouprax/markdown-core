package com.nouprax.markdown.core

/** A predefined profile, which a [Profile] starts from. */
public enum class ProfileBase {
    /** The Markdown Core dialect: every feature on. */
    CORE,

    /** Strict CommonMark 0.31.2: every feature off. */
    COMMON_MARK,
}

/**
 * The dialect a [Session] reads: a [base], plus the features in [enable],
 * minus those in [disable].
 *
 * ```kotlin
 * Profile.commonMark.enabling(Feature.TABLES, Feature.STRIKETHROUGH)
 * Profile.core.disabling(Feature.CITATIONS)
 * ```
 *
 * A profile is a value: [enabling] and [disabling] return another. One that
 * names a feature on both lists, or leaves a feature on without one it
 * requires ([Feature.SPANS] requires [Feature.ATTRIBUTES]), is refused when a
 * session takes it, with a [MarkdownCoreException] whose code is
 * [ErrorCode.INVALID_PROFILE].
 */
public class Profile private constructor(
    public val base: ProfileBase,
    public val enable: Set<Feature>,
    public val disable: Set<Feature>,
) {
    /** This profile with [features] added to its base. */
    public fun enabling(vararg features: Feature): Profile = Profile(base, enable + features, disable)

    /** This profile with [features] removed from its base. */
    public fun disabling(vararg features: Feature): Profile = Profile(base, enable, disable + features)

    override fun equals(other: Any?): Boolean =
        this === other ||
            (other is Profile && base == other.base && enable == other.enable && disable == other.disable)

    override fun hashCode(): Int = 31 * (31 * base.hashCode() + enable.hashCode()) + disable.hashCode()

    override fun toString(): String = "Profile(base=$base, enable=$enable, disable=$disable)"

    /** The codes of [features] as the C ABI reads them. */
    internal fun codes(features: Set<Feature>): ShortArray {
        val codes = ShortArray(features.size)
        features.forEachIndexed { index, feature -> codes[index] = feature.code.toShort() }
        return codes
    }

    public companion object {
        /** The Markdown Core dialect. */
        public val core: Profile = Profile(ProfileBase.CORE, emptySet(), emptySet())

        /** Strict CommonMark 0.31.2. */
        public val commonMark: Profile = Profile(ProfileBase.COMMON_MARK, emptySet(), emptySet())
    }
}
