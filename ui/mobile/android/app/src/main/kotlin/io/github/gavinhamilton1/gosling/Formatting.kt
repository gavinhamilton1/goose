package io.github.gavinhamilton1.gosling

import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.withStyle

private val marked = Regex("""\*\*(.+?)\*\*|`([^`\n]+)`""")

/** Shows bold and code. Everything else in goose's Markdown is left as written. */
fun formatted(text: String): AnnotatedString = buildAnnotatedString {
    var end = 0
    for (match in marked.findAll(text)) {
        append(text.substring(end, match.range.first))
        val bold = match.groups[1]
        val style = if (bold != null) {
            SpanStyle(fontWeight = FontWeight.Bold)
        } else {
            SpanStyle(fontFamily = FontFamily.Monospace)
        }
        withStyle(style) { append((bold ?: match.groups[2]!!).value) }
        end = match.range.last + 1
    }
    append(text.substring(end))
}
