gpui: Expose prompts that GPUI renders, such as every prompt on Linux, to assistive
technology. Screen readers find the message and its buttons, and no longer reach
the controls that the prompt covers. If you call `App::set_prompt_builder`, give the
elements of your prompt roles and labels.
