gpui: Paint small rounded or bordered quads as one primitive instead of up to
five, so frames with many of them, such as map markers, take less CPU time to
build.
