use super::push_data_url_filter;
use crate::FilterOp;
use crate::FilterOp::GaussianBlur;

fn lower(url: &str, id: &str) -> Option<Vec<FilterOp>> {
    let mut ops = Vec::new();
    push_data_url_filter(url, Some(id), &mut ops)?;
    Some(ops)
}

fn svg_url(filter: &str) -> String {
    format!("data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg'>{filter}</svg>#f")
}

#[test]
fn gaussian_blur_chains_lower_to_blur_ops() {
    let url = svg_url(
        "<filter id='g'/><filter id='f'><title>blur</title>\
             <feGaussianBlur in='SourceGraphic' stdDeviation='4'/>\
             <feGaussianBlur xmlns:x='urn:x' x:in='SourceAlpha' stdDeviation='2,2'/></filter>",
    );
    assert_eq!(
        lower(&url, "f"),
        Some(vec![GaussianBlur(4.0), GaussianBlur(2.0)])
    );
    let percent = "data:image/svg+xml;utf8,%3Csvg%20xmlns='http://www.w3.org/2000/svg'%3E\
                       %3Cfilter%20id='f'%3E%3CfeGaussianBlur%20stdDeviation='1'/%3E\
                       %3C/filter%3E%3C/svg%3E#f";
    assert_eq!(lower(percent, "f"), Some(vec![GaussianBlur(1.0)]));
    let base64 = "data:image/svg+xml;base64,\
                      PHN2ZyB4bWxucz0naHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmcnPjxmaWx0ZXIg\
                      aWQ9J2YnPjxmZUdhdXNzaWFuQmx1ciBzdGREZXZpYXRpb249JzMnLz48L2ZpbHRl\
                      cj48L3N2Zz4=";
    assert_eq!(lower(base64, "f"), Some(vec![GaussianBlur(3.0)]));
}

#[test]
fn disabled_blurs_pass_their_input_through() {
    let url = svg_url(
        "<filter id='f'><feGaussianBlur stdDeviation='0,0'/>\
             <feGaussianBlur stdDeviation='-3'/><feGaussianBlur/></filter>",
    );
    assert_eq!(lower(&url, "f"), Some(Vec::new()));
}

#[test]
fn unsupported_filters_are_not_lowered() {
    let filters = [
        "<filter id='f'><feGaussianBlur stdDeviation='0 5'/></filter>",
        "<filter id='f'><feGaussianBlur in='SourceAlpha' stdDeviation='4'/></filter>",
        "<filter id='f'><feGaussianBlur stdDeviation='4' x='0'/></filter>",
        "<filter id='f'><feColorMatrix type='saturate' values='0'/></filter>",
        "<filter id='f' primitiveUnits='objectBoundingBox'>\
             <feGaussianBlur stdDeviation='0.1'/></filter>",
        "<filter id='f'><feGaussianBlur stdDeviation='1'/>\
             <feGaussianBlur in='SourceGraphic' stdDeviation='1'/></filter>",
        "<filter id='f'><x:feGaussianBlur xmlns:x='urn:x' stdDeviation='1'/></filter>",
        "<filter id='f'></filter>",
        "<filter id='g'><feGaussianBlur stdDeviation='1'/></filter>",
        "<filter id='f'><feGaussianBlur stdDeviation='1'></filter>",
    ];
    for filter in filters {
        assert_eq!(lower(&svg_url(filter), "f"), None, "{filter}");
    }
    let blur = "<filter id='f'><feGaussianBlur stdDeviation='1'/></filter>";
    let foreign = format!("data:image/svg+xml,<svg xmlns='urn:x'>{blur}</svg>");
    assert_eq!(lower(&foreign, "f"), None);
    assert_eq!(lower(&svg_url(blur).replace("svg+xml", "png"), "f"), None);
}
