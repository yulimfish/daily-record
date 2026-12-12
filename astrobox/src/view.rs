use crate::astrobox::psys_host_v4::ui;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Div,
    P,
    Span,
    Button,
    Select,
    Option,
    Progress,
    Card,
    Separator,
    Badge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum On {
    Click,
    Change,
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq)]
enum Style {
    Flex,
    Row,
    Column,
    Gap(u32),
    Padding(u32),
    PaddingX(u32),
    PaddingY(u32),
    MarginTop(u32),
    AlignCenter,
    JustifyCenter,
    Bg(String),
    Color(String),
    FontSize(u32),
    Width(u32),
    WidthFull,
    Height(u32),
    Radius(u32),
    Border(u32, String),
    Disabled,
}

#[derive(Clone, Debug, PartialEq)]
pub struct View {
    kind: Kind,
    content: Option<String>,
    props: Vec<(String, String)>,
    styles: Vec<Style>,
    events: Vec<(On, String)>,
    children: Vec<View>,
}

#[allow(dead_code)]
impl View {
    pub fn new(kind: Kind, content: Option<&str>) -> Self {
        Self {
            kind,
            content: content.map(str::to_string),
            props: Vec::new(),
            styles: Vec::new(),
            events: Vec::new(),
            children: Vec::new(),
        }
    }

    pub fn col() -> Self {
        Self::new(Kind::Div, None).flex().column()
    }

    pub fn row() -> Self {
        Self::new(Kind::Div, None).flex().row_dir()
    }

    pub fn p(text: impl Into<String>) -> Self {
        let s = text.into();
        Self::new(Kind::P, Some(&s))
    }

    pub fn span(text: impl Into<String>) -> Self {
        let s = text.into();
        Self::new(Kind::Span, Some(&s))
    }

    pub fn button(label: impl Into<String>, event_id: impl Into<String>) -> Self {
        let s = label.into();
        Self::new(Kind::Button, Some(&s)).on(On::Click, event_id)
    }

    pub fn card() -> Self {
        Self::new(Kind::Card, None)
    }

    pub fn badge(label: impl Into<String>) -> Self {
        let s = label.into();
        Self::new(Kind::Badge, Some(&s))
    }

    pub fn separator() -> Self {
        Self::new(Kind::Separator, None)
    }

    pub fn prop(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.props.push((k.into(), v.into()));
        self
    }

    pub fn flex(mut self) -> Self {
        self.styles.push(Style::Flex);
        self
    }

    pub fn row_dir(mut self) -> Self {
        self.styles.push(Style::Row);
        self
    }

    pub fn column(mut self) -> Self {
        self.styles.push(Style::Column);
        self
    }

    pub fn gap(mut self, g: u32) -> Self {
        self.styles.push(Style::Gap(g));
        self
    }

    pub fn padding(mut self, v: u32) -> Self {
        self.styles.push(Style::Padding(v));
        self
    }

    pub fn padding_x(mut self, v: u32) -> Self {
        self.styles.push(Style::PaddingX(v));
        self
    }

    pub fn padding_y(mut self, v: u32) -> Self {
        self.styles.push(Style::PaddingY(v));
        self
    }

    pub fn margin_top(mut self, v: u32) -> Self {
        self.styles.push(Style::MarginTop(v));
        self
    }

    pub fn align_center(mut self) -> Self {
        self.styles.push(Style::AlignCenter);
        self
    }

    pub fn justify_center(mut self) -> Self {
        self.styles.push(Style::JustifyCenter);
        self
    }

    pub fn bg(mut self, c: impl Into<String>) -> Self {
        self.styles.push(Style::Bg(c.into()));
        self
    }

    pub fn color(mut self, c: impl Into<String>) -> Self {
        self.styles.push(Style::Color(c.into()));
        self
    }

    pub fn font_size(mut self, s: u32) -> Self {
        self.styles.push(Style::FontSize(s));
        self
    }

    pub fn width(mut self, w: u32) -> Self {
        self.styles.push(Style::Width(w));
        self
    }

    pub fn width_full(mut self) -> Self {
        self.styles.push(Style::WidthFull);
        self
    }

    pub fn height(mut self, h: u32) -> Self {
        self.styles.push(Style::Height(h));
        self
    }

    pub fn radius(mut self, r: u32) -> Self {
        self.styles.push(Style::Radius(r));
        self
    }

    pub fn border(mut self, w: u32, c: impl Into<String>) -> Self {
        self.styles.push(Style::Border(w, c.into()));
        self
    }

    pub fn disabled(mut self) -> Self {
        self.styles.push(Style::Disabled);
        self
    }

    pub fn on(mut self, on: On, event_id: impl Into<String>) -> Self {
        self.events.push((on, event_id.into()));
        self
    }

    pub fn child(mut self, child: View) -> Self {
        self.children.push(child);
        self
    }

    pub fn children(mut self, children: impl IntoIterator<Item = View>) -> Self {
        self.children.extend(children);
        self
    }

    pub fn into_element(self) -> ui::Element {
        let elem_type = match self.kind {
            Kind::Div => ui::ElementType::Div,
            Kind::P => ui::ElementType::P,
            Kind::Span => ui::ElementType::Span,
            Kind::Button => ui::ElementType::Button,
            Kind::Select => ui::ElementType::Select,
            Kind::Option => ui::ElementType::Option,
            Kind::Progress => ui::ElementType::Progress,
            Kind::Card => ui::ElementType::Card,
            Kind::Separator => ui::ElementType::Separator,
            Kind::Badge => ui::ElementType::Badge,
        };
        let mut el = ui::Element::new(elem_type, self.content.as_deref());
        for (k, v) in self.props {
            el = el.prop(&k, &v);
        }
        for s in self.styles {
            el = match s {
                Style::Flex => el.flex(),
                Style::Row => el.flex_direction(ui::FlexDirection::Row),
                Style::Column => el.flex_direction(ui::FlexDirection::Column),
                Style::Gap(g) => el.gap(g),
                Style::Padding(v) => el.padding(v),
                Style::PaddingX(v) => el.padding_left(v).padding_right(v),
                Style::PaddingY(v) => el.padding_top(v).padding_bottom(v),
                Style::MarginTop(v) => el.margin_top(v),
                Style::AlignCenter => el.align_center(),
                Style::JustifyCenter => el.justify_center(),
                Style::Bg(c) => el.bg(&c),
                Style::Color(c) => el.text_color(&c),
                Style::FontSize(s) => el.size(s),
                Style::Width(w) => el.width(w),
                Style::WidthFull => el.width_full(),
                Style::Height(h) => el.height(h),
                Style::Radius(r) => el.radius(r),
                Style::Border(w, c) => el.border(w, &c),
                Style::Disabled => el.disabled(),
            };
        }
        for (on, id) in self.events {
            let ev = match on {
                On::Click => ui::Event::Click,
                On::Change => ui::Event::Change,
            };
            el = el.on(ev, &id);
        }
        for c in self.children {
            el = el.child(c.into_element());
        }
        el
    }
}
