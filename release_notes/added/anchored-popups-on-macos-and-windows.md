gpui: `WindowKind::AnchoredPopup` now opens native popups on macOS and Windows,
using the same placement rules as Wayland. On macOS, a popup is a transparent
child window: the application draws its shape and the system draws its shadow.
On Windows 11, the system draws a popup's rounded corners, border, and shadow.
X11 and the web still return `PopupNotSupportedError`.
