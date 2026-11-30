package com.nouprax.markdown.core

public class FormulaBlock internal constructor(
    public val literal: String,
    override val id: MarkupID,
    override val span: Bounds,
    override val anchor: String?,
    override val attributes: Attributes,
) : Markup()
