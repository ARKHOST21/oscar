# Manim Building Blocks

Manim Community Edition API patterns used in explainer scenes.
- **Text and math:** `Text`, `MarkupText` (Pango markup, including `<span letter_spacing="...">`), `MathTex(r"...")` and `Tex(r"...")` (LaTeX; always raw strings). Color parts with `MathTex(r"a^2", "+", r"b^2")` and index the pieces, or `set_color_by_tex`.
- **Derivations:** `TransformMatchingTex(old, new)` morphs matching parts; keep each step a separate `MathTex` and align on `=` with `.next_to(prev, DOWN).align_to(prev, LEFT)`.
- **Shapes and layout:** `Circle`, `Square`, `Rectangle`, `RoundedRectangle`, `Line`, `Arrow`, `DashedLine`, `Dot`, `NumberLine`; `VGroup(...).arrange(RIGHT, buff=0.5)`, `.next_to()`, `.to_edge(DOWN, buff=0.5)`, `.align_to()`.
- **Annotations:** `SurroundingRectangle`, `Brace(mob, DOWN).get_text("n")`, `Angle`, `Indicate`, `Circumscribe`, `Flash`. Fade annotations out once they have done their job.
- **Animation composition:** `LaggedStart(..., lag_ratio=0.2)`, `AnimationGroup`, `Succession`, `.animate` chains (`mob.animate.shift(RIGHT).set_color(RED)`), rate functions (`smooth`, `there_and_back`, `rate_functions.ease_out_cubic`).
- **Live values:** `t = ValueTracker(0)`; `always_redraw(lambda: ...)` or `mob.add_updater(lambda m: ...)`; animate with `self.play(t.animate.set_value(5), run_time=3)`. `DecimalNumber` with an updater for counters.
- **Graphs and data:** `Axes(x_range=[0, 10, 1], y_range=[0, 5, 1], axis_config={"include_numbers": True})`, `axes.plot(lambda x: ...)`, `axes.get_area(graph, x_range=[a, b])`, `axes.get_riemann_rectangles`, `BarChart(values, bar_names=[...])`. For algorithms, model array cells as `Square`s with `Text` labels in a `Group`, and swap with `.animate.move_to()`.
- **Camera:** `MovingCameraScene` with `self.camera.frame.animate.scale(0.5).move_to(target)` for zooms; `ThreeDScene` with `self.set_camera_orientation(phi=70*DEGREES, theta=-45*DEGREES)`, `Surface(lambda u, v: ...)`, `self.begin_ambient_camera_rotation(rate=0.1)`.
- **Transitions between scenes:** clean break (fade everything, short wait), carry-forward (keep one element on screen and start the next scene with it), transform bridge (end on a shape the next scene morphs).
