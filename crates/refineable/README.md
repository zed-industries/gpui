# gpui_refineable

Derive `Refineable` to apply partial updates to a struct. For example,
a theme can override a label's font size without changing its color.

Add the dependency under the name `refineable`, which the derive macro
uses in the code it generates:

```sh
cargo add gpui_refineable --rename refineable
```

```rust
use refineable::Refineable;

#[derive(Clone, Refineable)]
struct Label {
    size: u32,
    color: u32,
}

let mut label = Label { size: 12, color: 0xff0000 };
label.refine(&LabelRefinement { size: Some(16), color: None });
assert_eq!(label.size, 16);
assert_eq!(label.color, 0xff0000);
```

Mark nested fields with `#[refineable]` to update their individual fields
instead of replacing the whole value.

[API reference](https://docs.rs/gpui_refineable)
