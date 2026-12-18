gpui: Reuse alpha masks across nearby sizes of SVGs loaded with
`svg().external_path()` to avoid repeatedly decoding bitmaps during resizing.
