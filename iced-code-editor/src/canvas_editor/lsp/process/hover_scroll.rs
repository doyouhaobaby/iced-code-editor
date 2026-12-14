//! Keep a drag anchored in the full document while the viewport moves.
use iced::advanced::widget::{Operation, Tree, operation, tree};
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, renderer};
use iced::time::{Duration, Instant};
use iced::widget::{Id, scrollable};
use iced::{
    Element, Event, Length, Point, Rectangle, Renderer, Size, Theme, Vector,
    mouse, window,
};
use std::cell::Cell;

pub(super) struct ScrollState {
    id: Id,
    pressed: Cell<bool>,
    next: Cell<Option<Instant>>,
}

impl Default for ScrollState {
    fn default() -> Self {
        Self {
            id: Id::unique(),
            pressed: Cell::new(false),
            next: Cell::new(None),
        }
    }
}

impl ScrollState {
    pub(super) fn active(&self) -> bool {
        self.pressed.get()
    }
}

pub(super) struct HoverScroll<'a, M> {
    pub viewport: Element<'a, M>,
    pub scroll: &'a ScrollState,
    pub line_height: f32,
}

// Use the actual laid-out height, including wrapped Markdown lines.
struct Step(f32);

impl Operation for Step {
    fn traverse(&mut self, _: &mut dyn FnMut(&mut dyn Operation)) {}

    fn scrollable(
        &mut self,
        _: Option<&Id>,
        bounds: Rectangle,
        content: Rectangle,
        offset: Vector,
        state: &mut dyn operation::Scrollable,
    ) {
        let max = (content.height - bounds.height).max(0.);
        let y = (offset.y + self.0).clamp(0., max);
        state.scroll_to(scrollable::AbsoluteOffset { x: None, y: Some(y) });
        self.0 = y - offset.y;
    }
}

impl<M> Widget<M, Theme, Renderer> for HoverScroll<'_, M> {
    fn size(&self) -> Size<Length> {
        self.viewport.as_widget().size()
    }

    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<ScrollState>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(self.scroll.id.clone())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.viewport)]
    }

    fn diff(&self, tree: &mut Tree) {
        // A new response can replace the card without first closing it.
        if tree.state.downcast_ref::<Id>() != &self.scroll.id {
            tree.state = self.state();
            tree.children = self.children();
            return;
        }
        tree.diff_children(std::slice::from_ref(&self.viewport));
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.viewport.as_widget_mut().layout(
            &mut tree.children[0],
            renderer,
            limits,
        )
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        self.viewport.as_widget_mut().operate(
            &mut tree.children[0],
            layout,
            renderer,
            operation,
        );
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.viewport.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.viewport.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            renderer,
        )
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, M>,
        viewport: &Rectangle,
    ) {
        let widget = self.viewport.as_widget_mut();
        let tree = &mut tree.children[0];
        let bounds = layout.bounds();
        let Some(content) = layout.children().next() else { return };
        let text = content.bounds();
        let moved =
            matches!(event, Event::Mouse(mouse::Event::CursorMoved { .. }));
        let wheel =
            matches!(event, Event::Mouse(mouse::Event::WheelScrolled { .. }));
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                self.scroll
                    .pressed
                    .set(cursor.is_over(bounds) && cursor.is_over(text));
                self.scroll.next.set(None);
            }
            Event::Mouse(
                mouse::Event::ButtonReleased(mouse::Button::Left)
                | mouse::Event::CursorLeft,
            )
            | Event::Window(window::Event::Unfocused) => {
                self.scroll.pressed.set(false);
                self.scroll.next.set(None);
            }
            _ => {}
        }
        let pointer = cursor.land().position().filter(|_| self.scroll.active());
        let clamped = pointer.map(|p| {
            Point::new(
                p.x.clamp(text.x, text.x + (text.width - 1.).max(0.)),
                p.y.clamp(bounds.y, bounds.y + (bounds.height - 1.).max(0.)),
            )
        });
        let drag_cursor =
            clamped.map(mouse::Cursor::Available).unwrap_or(cursor);
        widget.update(
            tree,
            event,
            layout,
            if moved || wheel { drag_cursor } else { cursor },
            renderer,
            clipboard,
            shell,
            viewport,
        );

        let Some(position) = clamped else { return };
        let mut refresh = wheel;
        let edge = (self.line_height * 0.4).min(bounds.height / 3.);
        let y = position.y - bounds.y;
        let direction = if y < edge {
            -1.
        } else if y >= bounds.height - edge {
            1.
        } else {
            0.
        };
        let interval = Duration::from_millis(65);
        if direction == 0. || text.height <= bounds.height {
            self.scroll.next.set(None);
        } else if moved {
            let next = self
                .scroll
                .next
                .get()
                .unwrap_or_else(|| Instant::now() + interval);
            self.scroll.next.set(Some(next));
            shell.request_redraw_at(next);
        } else if let Event::Window(window::Event::RedrawRequested(now)) = event
            && let Some(next) = self.scroll.next.get()
        {
            if *now >= next {
                let mut step = Step(direction * self.line_height);
                widget.operate(tree, layout, renderer, &mut step);
                refresh = step.0.abs() > 0.;
                self.scroll.next.set(refresh.then_some(*now + interval));
            }
            if let Some(next) = self.scroll.next.get() {
                shell.request_redraw_at(next);
            }
        }
        // Scrollable translates cursor coordinates for its child. Re-hit-test
        // at the stationary pointer after a wheel event or timed scroll.
        if refresh {
            widget.update(
                tree,
                &Event::Mouse(mouse::Event::CursorMoved { position }),
                layout,
                drag_cursor,
                renderer,
                clipboard,
                shell,
                viewport,
            );
        }
        if moved || wheel {
            shell.capture_event();
        }
    }
}
