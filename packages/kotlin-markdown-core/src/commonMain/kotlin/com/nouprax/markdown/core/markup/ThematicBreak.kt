package com.nouprax.markdown.core

public class ThematicBreak internal constructor(
    override val id: MarkupID,
    override val span: Bounds,
    override val anchor: String?,
    override val attributes: Attributes,
) : Markup()
