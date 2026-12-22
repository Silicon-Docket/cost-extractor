use cost_extractor::extractors::base::{
    BoundingBox, PositionedToken, Provenance, TextSegment, evidence_for_span,
};

fn segment(text: &str, tokens: Vec<PositionedToken>) -> TextSegment {
    TextSegment {
        text: text.to_string(),
        location: "page 1".to_string(),
        provenance: Provenance::Ocr,
        tokens,
        render_scale: None,
        page_image: None,
    }
}

fn token(
    text: &str,
    start: usize,
    end: usize,
    bbox: BoundingBox,
    confidence: f64,
) -> PositionedToken {
    PositionedToken {
        text: text.to_string(),
        start,
        end,
        bbox,
        confidence,
    }
}

#[test]
fn span_covering_one_token_reports_that_tokens_box_and_confidence() {
    let seg = segment(
        "Total $940.00",
        vec![
            token("Total", 0, 5, BoundingBox::new(10, 20, 50, 12), 96.0),
            token("$940.00", 6, 13, BoundingBox::new(70, 20, 80, 12), 54.0),
        ],
    );
    let evidence = evidence_for_span(&seg, 6, 13).unwrap();
    assert_eq!(evidence.bbox, BoundingBox::new(70, 20, 80, 12));
    assert_eq!(evidence.confidence, 54.0);
}

#[test]
fn span_across_two_tokens_unions_the_boxes() {
    let seg = segment(
        "$ 940.00",
        vec![
            token("$", 0, 1, BoundingBox::new(10, 20, 10, 12), 88.0),
            token("940.00", 2, 8, BoundingBox::new(30, 18, 60, 16), 61.0),
        ],
    );
    let evidence = evidence_for_span(&seg, 0, 8).unwrap();
    assert_eq!(evidence.bbox, BoundingBox::new(10, 18, 80, 16));
}

#[test]
fn span_across_two_tokens_takes_the_worst_confidence() {
    let seg = segment(
        "$ 940.00",
        vec![
            token("$", 0, 1, BoundingBox::new(10, 20, 10, 12), 88.0),
            token("940.00", 2, 8, BoundingBox::new(30, 18, 60, 16), 61.0),
        ],
    );
    let evidence = evidence_for_span(&seg, 0, 8).unwrap();
    assert_eq!(evidence.confidence, 61.0);
}

#[test]
fn partial_overlap_still_counts_the_token() {
    let seg = segment(
        "USD940.00",
        vec![token(
            "USD940.00",
            0,
            9,
            BoundingBox::new(10, 20, 90, 12),
            73.0,
        )],
    );
    let evidence = evidence_for_span(&seg, 3, 9).unwrap();
    assert_eq!(evidence.bbox, BoundingBox::new(10, 20, 90, 12));
    assert_eq!(evidence.confidence, 73.0);
}

#[test]
fn segment_from_the_text_layer_has_no_evidence() {
    let seg = TextSegment::new("Total $940.00", "page 1");
    assert!(evidence_for_span(&seg, 6, 13).is_none());
}

#[test]
fn span_touching_no_token_has_no_evidence() {
    let seg = segment(
        "Total $940.00",
        vec![token("Total", 0, 5, BoundingBox::new(10, 20, 50, 12), 96.0)],
    );
    assert!(evidence_for_span(&seg, 6, 13).is_none());
}

#[test]
fn zero_width_span_touching_no_token_has_no_evidence() {
    let seg = segment(
        "ab",
        vec![token("ab", 0, 2, BoundingBox::new(10, 20, 20, 12), 90.0)],
    );
    assert!(evidence_for_span(&seg, 2, 2).is_none());
}
