gpui: `Rgba::blend` and `Hsla::blend` now account for background alpha when compositing over transparent or translucent backgrounds. [Update color blending](#migration) if your app relied on the previous behavior.

## Update color blending

Compositing over a non-opaque background now accounts for both colors’ alpha values instead of keeping the background’s alpha.

If you blended over a transparent base and forced the result opaque, make the base opaque before blending to keep the tint:

```rust
// Before: yields opaque `hover` when `background` is transparent
let overlay_hover = background.blend(hover).alpha(1.0);

// After: tints the opaque base
let overlay_hover = background.alpha(1.0).blend(hover);
```

Blending a translucent highlight over a transparent background now stays visible instead of becoming transparent, so skip painting that blended fill over an already highlighted translucent surface to avoid applying the highlight twice.
