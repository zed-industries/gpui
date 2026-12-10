gpui: `ClipboardItem::text` joins file paths with newlines when it falls back
to an item's paths. Before, the paths were joined with no separator.
