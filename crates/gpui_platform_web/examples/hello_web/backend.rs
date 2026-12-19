pub fn requested_backend() -> gpui_platform::WebBackendPreference {
    let search = web_sys::window()
        .and_then(|window| window.location().search().ok())
        .unwrap_or_default();
    let mut params = search.trim_start_matches('?').split('&');
    if params
        .clone()
        .any(|parameter| parameter == "backend=webgpu")
    {
        gpui_platform::WebBackendPreference::WebGpu
    } else if params.any(|parameter| parameter == "backend=webgl") {
        gpui_platform::WebBackendPreference::WebGl
    } else {
        gpui_platform::WebBackendPreference::Auto
    }
}
