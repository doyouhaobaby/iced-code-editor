//! Keep a drag anchored in the full document while the viewport moves.
use super::hover::Target;
use iced::advanced::widget::{Operation, Tree, operation, tree};
use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, renderer};
use iced::advanced::{Renderer as _, text::Renderer as _};
use iced::time::{Duration, Instant};
use iced::widget::{Id, scrollable};
use iced::{
    Element, Event, Length, Point, Rectangle, Renderer, Size, Theme, Vector,
    mouse, window,
};
use std::cell::Cell;

const DRAG_THRESHOLD: f32 = 4.;

pub(super) struct ScrollState {
    id: Id,
    pressed: Cell<bool>,
    link: Cell<Option<(usize, Point)>>,
    offset: Cell<Vector>,
    next: Cell<Option<Instant>>,
}

impl Default for ScrollState {
    fn default() -> Self {
        Self {
            id: Id::unique(),
            pressed: Cell::new(false),
            link: Cell::new(None),
            offset: Cell::default(),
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
    pub hover: &'a super::hover::Hover,
    pub line_height: f32,
    pub font_size: f32,
    pub on_file: Box<dyn Fn(std::path::PathBuf, usize, usize) -> M + 'a>,
}

impl<M> HoverScroll<'_, M> {
    fn hit(&self, layout: Layout<'_>, cursor: mouse::Cursor) -> Option<usize> {
        let bounds = layout
            .bounds()
            .intersection(&layout.children().next()?.bounds())?;
        let point =
            cursor.position_in(bounds)? + self.hover.scroll.offset.get();
        self.hover.links.iter().position(|link| {
            link.regions.borrow().iter().any(|rect| rect.contains(point))
        })
    }
}

struct ReadOffset(Vector);
impl Operation for ReadOffset {
    fn traverse(&mut self, _: &mut dyn FnMut(&mut dyn Operation)) {}
    fn scrollable(
        &mut self,
        _: Option<&Id>,
        _: Rectangle,
        _: Rectangle,
        offset: Vector,
        _: &mut dyn operation::Scrollable,
    ) {
        self.0 = offset;
    }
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
        tree::State::new(self.hover.scroll.id.clone())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.viewport)]
    }

    fn diff(&self, tree: &mut Tree) {
        // A new response can replace the card without first closing it.
        if tree.state.downcast_ref::<Id>() != &self.hover.scroll.id {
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
        let node = self.viewport.as_widget_mut().layout(
            &mut tree.children[0],
            renderer,
            limits,
        );
        if let Some(content) = node.children().first() {
            self.hover.layout_links(
                renderer.default_font(),
                self.font_size,
                self.line_height,
                content.bounds().width,
            );
        }
        node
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
        if let Some(index) = self.hit(layout, cursor)
            && let Some(clip) = layout.bounds().intersection(viewport)
        {
            let offset = layout.bounds().position()
                - Point::ORIGIN
                - self.hover.scroll.offset.get();
            renderer.with_layer(clip, |renderer| {
                for rect in self.hover.links[index].regions.borrow().iter() {
                    let mut bounds = *rect + offset;
                    bounds.y += bounds.height - 2.;
                    bounds.height = 1.;
                    renderer.fill_quad(
                        renderer::Quad { bounds, ..Default::default() },
                        super::overlay::accent(theme),
                    );
                }
            });
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        if self.hit(layout, cursor).is_some() {
            return mouse::Interaction::Pointer;
        }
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
        let hit = self.hit(layout, cursor);
        let widget = self.viewport.as_widget_mut();
        let tree = &mut tree.children[0];
        let bounds = layout.bounds();
        let Some(content) = layout.children().next() else { return };
        let text = content.bounds();
        let moved =
            matches!(event, Event::Mouse(mouse::Event::CursorMoved { .. }));
        let wheel =
            matches!(event, Event::Mouse(mouse::Event::WheelScrolled { .. }));
        let scroll = &self.hover.scroll;
        if moved && !self.hover.links.is_empty() {
            shell.request_redraw();
        }
        // Defer text selection until a real drag. A click can include
        // duplicate move events or small trackpad movements.
        if moved && let Some((_, origin)) = scroll.link.get() {
            if cursor
                .land()
                .position()
                .is_some_and(|p| p.distance(origin) <= DRAG_THRESHOLD)
            {
                shell.capture_event();
                return;
            }
            scroll.link.set(None);
            widget.update(
                tree,
                &Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
                layout,
                mouse::Cursor::Available(origin),
                renderer,
                clipboard,
                shell,
                viewport,
            );
        }
        if wheel && scroll.link.take().is_some() {
            scroll.pressed.set(false);
        }
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                scroll.link.set(hit.zip(cursor.position()));
                self.hover
                    .scroll
                    .pressed
                    .set(cursor.is_over(bounds) && cursor.is_over(text));
                scroll.next.set(None);
                if hit.is_some() {
                    shell.capture_event();
                    return;
                }
            }
            Event::Mouse(
                mouse::Event::ButtonReleased(mouse::Button::Left)
                | mouse::Event::CursorLeft,
            )
            | Event::Window(window::Event::Unfocused) => {
                scroll.pressed.set(false);
                scroll.next.set(None);
                if let Some((index, origin)) = scroll.link.take()
                    && matches!(
                        event,
                        Event::Mouse(mouse::Event::ButtonReleased(_))
                    )
                    && hit == Some(index)
                    && cursor
                        .position()
                        .is_some_and(|p| p.distance(origin) <= DRAG_THRESHOLD)
                {
                    match &self.hover.links[index].target {
                        Target::Web(url) => self.hover.open_web(url),
                        Target::File(path, line, column) => shell.publish(
                            (self.on_file)(path.clone(), *line, *column),
                        ),
                    }
                    shell.capture_event();
                    return;
                }
            }
            _ => {}
        }
        let pointer =
            cursor.land().position().filter(|_| self.hover.scroll.active());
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

        if !self.hover.links.is_empty() {
            let mut offset = ReadOffset(Vector::default());
            widget.operate(tree, layout, renderer, &mut offset);
            self.hover.scroll.offset.set(offset.0);
        }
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
            self.hover.scroll.next.set(None);
        } else if moved {
            let next = self
                .hover
                .scroll
                .next
                .get()
                .unwrap_or_else(|| Instant::now() + interval);
            self.hover.scroll.next.set(Some(next));
            shell.request_redraw_at(next);
        } else if let Event::Window(window::Event::RedrawRequested(now)) = event
            && let Some(next) = self.hover.scroll.next.get()
        {
            if *now >= next {
                let mut step = Step(direction * self.line_height);
                widget.operate(tree, layout, renderer, &mut step);
                refresh = step.0.abs() > 0.;
                if refresh {
                    self.hover.scroll.link.set(None);
                    self.hover.scroll.offset.set(
                        self.hover.scroll.offset.get()
                            + Vector::new(0., step.0),
                    );
                }
                self.hover.scroll.next.set(refresh.then_some(*now + interval));
            }
            if let Some(next) = self.hover.scroll.next.get() {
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
