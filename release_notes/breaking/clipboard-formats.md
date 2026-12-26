gpui: Offer HTML, RTF and custom formats alongside plain text in a single
`ClipboardItem`. Update exhaustive matches on `ClipboardEntry` to handle
`Html`, `Rtf` and `Custom { format, data }`. Use `App::read_custom_clipboard_format`
to request an application-specific format by name from the given `ClipboardKind`.
On Linux and FreeBSD, writing to the primary selection still offers only plain text.
