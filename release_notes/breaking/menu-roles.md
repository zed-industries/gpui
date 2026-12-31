gpui: Use `MenuRole` to keep macOS window commands and Services when
localizing menu titles. [Update menu declarations](#migration).

## Update menu declarations

Add `role: None` to existing `Menu` literals and account for `role` in
exhaustive patterns. `Menu::new` defaults to no role.

Mark the Window menu explicitly, even if its title is English:

```rust
Menu::new("창").role(MenuRole::Window).items(window_items)
```

For one release, if no menu has the Window role, GPUI still recognizes a
top-level menu named `"Window"` on macOS and logs a warning once.

Replace `MenuItem::os_submenu("Services", SystemMenuType::Services)` with a
submenu that has the Services role. `MenuRole::Services` exists only on macOS,
so gate the submenu and any separator that belongs to it:

```rust
Menu::new("App").items([
    #[cfg(target_os = "macos")]
    MenuItem::submenu(Menu::new("Services").role(MenuRole::Services)),
    #[cfg(target_os = "macos")]
    MenuItem::separator(),
    MenuItem::action("Quit", Quit),
])
```

`MenuItem::SystemMenu`, `MenuItem::os_submenu`, `OsMenu` and `SystemMenuType`
are deprecated and remain available for one release.

The first menu with each role wins. Platforms without the corresponding
system menu ignore the role. Roles only apply to menus passed to
`App::set_menus`, not to Dock submenus.
