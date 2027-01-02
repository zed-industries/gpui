gpui_platform_windows: Draw fallback text with the font face DirectWrite chose
for it. Wrong or missing glyphs could appear when the fallback family had a
closer match by name, weight and style.
