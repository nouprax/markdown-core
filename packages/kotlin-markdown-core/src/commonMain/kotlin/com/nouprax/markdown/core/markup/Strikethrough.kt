package com.nouprax.markdown.core

public class Strikethrough internal constructor(
    public val content: kotlin.collections.List<Markup>,
    override val id: MarkupID,
    override val span: Bounds,
    override val anchor: String?,
    override val attributes: Attributes,
) : Markup()
