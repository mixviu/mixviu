// SPDX-License-Identifier: MIT OR Apache-2.0
use crate::svg::Svg;

fn svg_error(body: &str) -> String {
    let source =
        format!("<svg xmlns='http://www.w3.org/2000/svg' width='16' height='16'>{body}</svg>");
    Svg::read(source.as_bytes())
        .err()
        .expect("SVG must be refused")
}

#[test]
fn svg_refuses_oversize_embedded_png_header() {
    // IHDR declares 65535×65535. There is no compressed pixel data.
    let png =
        "%89PNG%0D%0A%1A%0A%00%00%00%0DIHDR%00%00%FF%FF%00%00%FF%FF%01%00%00%00%00%00%00%00%00";
    assert_eq!(
        svg_error(&format!("<image width='0' href='data:image/png,{png}'/>")),
        "SVG embedded image header exceeds side limit"
    );
}

#[test]
fn svg_refuses_missing_raster_dimensions() {
    assert_eq!(
        svg_error("<image href='data:image/png,%89PNG%0D%0A%1A%0A'/>"),
        "SVG embedded image dimensions could not be read"
    );
    assert_eq!(
        svg_error("<image href='data:image/png;base64,!'/>"),
        "SVG embedded image has an invalid data URI"
    );
}

#[test]
fn svg_refuses_over_budget_embedded_rasters() {
    // Each IHDR declares 3072×1536, under the budget on its own.
    let png =
        "%89PNG%0D%0A%1A%0A%00%00%00%0DIHDR%00%00%0C%00%00%00%06%00%01%00%00%00%00%00%00%00%00";
    let image = format!("<image href='data:image/png,{png}'/>");
    assert_eq!(
        svg_error(&image.repeat(2)),
        "SVG embedded image over pixel budget"
    );
}

#[test]
fn svg_refuses_non_raster_data() {
    assert_eq!(
        svg_error("<image href='data:image/svg+xml,%3Csvg%2F%3E'/>"),
        "SVG embedded image must be PNG, JPEG, GIF or WebP"
    );
}

#[test]
fn svg_refuses_too_many_nodes_and_too_much_nesting() {
    assert_eq!(
        svg_error(&"<rect/>".repeat(4096)),
        "SVG node limit exceeded"
    );
    assert_eq!(
        svg_error(&format!("{}{}", "<g>".repeat(128), "</g>".repeat(128))),
        "SVG depth limit exceeded"
    );
}
