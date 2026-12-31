#![forbid(unsafe_code)]
//! DANAI semantic design tokens built on Katang's typed style primitives.

use katang_style::{Border, BorderStyle, Edges, Length, LengthError, Style};

/// Semantic palette. Values are renderer-independent Katang colors.
pub mod palette {
    use katang_visual::Color;

    pub fn canvas() -> Color {
        Color::new(0.055, 0.067, 0.063, 1.0)
    }

    pub fn surface() -> Color {
        Color::new(0.090, 0.102, 0.094, 1.0)
    }

    pub fn surface_raised() -> Color {
        Color::new(0.120, 0.137, 0.125, 1.0)
    }

    pub fn border() -> Color {
        Color::new(0.170, 0.190, 0.175, 1.0)
    }

    pub fn text() -> Color {
        Color::new(0.925, 0.940, 0.910, 1.0)
    }

    pub fn muted() -> Color {
        Color::new(0.570, 0.615, 0.575, 1.0)
    }

    pub fn accent() -> Color {
        Color::new(0.790, 0.950, 0.470, 1.0)
    }

    pub fn warning() -> Color {
        Color::new(0.900, 0.710, 0.400, 1.0)
    }

    pub fn danger() -> Color {
        Color::new(0.900, 0.480, 0.440, 1.0)
    }
}

/// Converts the semantic Katang palette into renderer-facing CSS custom properties.
#[must_use]
pub fn css_variables() -> String {
    fn channel(value: f64) -> u8 {
        (value.clamp(0.0, 1.0) * 255.0).round() as u8
    }

    fn color(value: katang_visual::Color) -> String {
        format!(
            "rgb({} {} {})",
            channel(value.red),
            channel(value.green),
            channel(value.blue)
        )
    }

    format!(
        "--danai-canvas:{};--danai-surface:{};--danai-raised:{};--danai-border:{};--danai-text:{};--danai-muted:{};--danai-accent:{};--danai-warning:{};--danai-danger:{}",
        color(palette::canvas()),
        color(palette::surface()),
        color(palette::surface_raised()),
        color(palette::border()),
        color(palette::text()),
        color(palette::muted()),
        color(palette::accent()),
        color(palette::warning()),
        color(palette::danger()),
    )
}

/// Returns a Katang style for a standard DANAI surface.
pub fn surface_style() -> Result<Style, LengthError> {
    Ok(Style::new()
        .background(palette::surface())
        .foreground(palette::text())
        .padding(Edges::all(Length::px(16.0)?))
        .border_radius(Length::px(8.0)?)
        .border(Border::new(
            Length::px(1.0)?,
            palette::border(),
            BorderStyle::Solid,
        )))
}

/// Returns a Katang style for the primary action surface.
pub fn primary_action_style() -> Result<Style, LengthError> {
    Ok(Style::new()
        .background(palette::accent())
        .foreground(palette::canvas())
        .padding(Edges::axes(Length::px(10.0)?, Length::px(14.0)?))
        .border_radius(Length::px(6.0)?))
}

#[cfg(test)]
mod tests {
    use super::{palette, primary_action_style, surface_style};

    #[test]
    fn semantic_palette_roles_are_distinct() {
        assert_ne!(palette::canvas(), palette::surface());
        assert_ne!(palette::text(), palette::muted());
        assert_ne!(palette::accent(), palette::warning());
    }

    #[test]
    fn katang_styles_are_constructible() {
        assert!(surface_style().is_ok());
        assert!(primary_action_style().is_ok());
    }
}
