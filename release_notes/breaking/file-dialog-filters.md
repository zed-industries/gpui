gpui: Open and Save dialogs now accept named file type filters. Add
`filters: vec![]` to existing `PathPromptOptions` literals to keep the
platform default. For Save, pass `NewPathPromptOptions` to
`App::prompt_for_new_path_with_options`. Existing calls to
`App::prompt_for_new_path` still work. Custom `Platform` backends must
implement `prompt_for_new_path_with_options` in place of
`prompt_for_new_path`.
