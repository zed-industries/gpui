gpui_platform_apple: Stop thickening text on macOS when an app turns font
smoothing off for its own process by overriding `AppleFontSmoothing` in
`NSArgumentDomain`. Text drawn with smoothing on is unchanged.
