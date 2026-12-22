use cost_extractor::extractors::base::BoundingBox;
use cost_extractor::ocr_reader::{OcrRow, tokens_from_ocr_rows, tokens_from_tsv};

fn word(text: &str) -> OcrRow {
    OcrRow::word(text)
}

#[test]
fn words_on_one_line_join_with_spaces() {
    let mut a = word("Total");
    a.left = 10;
    let mut b = word("$940.00");
    b.left = 70;
    let (text, _) = tokens_from_ocr_rows(&[a, b]);
    assert_eq!(text, "Total $940.00");
}

#[test]
fn token_offsets_index_into_the_joined_text() {
    let (text, tokens) = tokens_from_ocr_rows(&[word("Total"), word("$940.00")]);
    let amount = &tokens[1];
    assert_eq!(&text[amount.start..amount.end], "$940.00");
}

#[test]
fn token_carries_its_box_and_confidence() {
    let mut row = word("$940.00");
    row.confidence = 54.0;
    row.left = 70;
    row.top = 20;
    row.width = 80;
    row.height = 12;
    let (_, tokens) = tokens_from_ocr_rows(&[row]);
    assert_eq!(tokens[0].bbox, BoundingBox::new(70, 20, 80, 12));
    assert_eq!(tokens[0].confidence, 54.0);
}

#[test]
fn a_new_line_becomes_a_newline_not_a_space() {
    let mut a = word("Invoice");
    a.line_num = 1;
    let mut b = word("Total");
    b.line_num = 2;
    let (text, _) = tokens_from_ocr_rows(&[a, b]);
    assert_eq!(text, "Invoice\nTotal");
}

#[test]
fn a_new_block_also_breaks_the_line() {
    let mut a = word("Header");
    a.block_num = 1;
    let mut b = word("Body");
    b.block_num = 2;
    let (text, _) = tokens_from_ocr_rows(&[a, b]);
    assert_eq!(text, "Header\nBody");
}

#[test]
fn layout_rows_without_text_are_dropped() {
    let mut empty = word("");
    empty.confidence = -1.0;
    let mut spaces = word("   ");
    spaces.confidence = -1.0;
    let (text, tokens) = tokens_from_ocr_rows(&[empty, word("Total"), spaces]);
    assert_eq!(text, "Total");
    assert_eq!(tokens.len(), 1);
}

#[test]
fn unrecognised_words_are_dropped() {
    let mut bad = word("~~");
    bad.confidence = -1.0;
    let (text, tokens) = tokens_from_ocr_rows(&[word("Total"), bad]);
    assert_eq!(text, "Total");
    assert_eq!(tokens.len(), 1);
}

#[test]
fn tsv_parsing_reads_confidence_and_text() {
    let tsv = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n\
5\t1\t1\t1\t1\t1\t10\t20\t50\t12\t87\tTotal\n\
5\t1\t1\t1\t1\t2\t70\t20\t80\t12\t54\t$940.00\n";
    let (text, tokens) = tokens_from_tsv(tsv);
    assert_eq!(text, "Total $940.00");
    assert_eq!(tokens.len(), 2);
    assert_eq!(tokens[1].confidence, 54.0);
    assert_eq!(tokens[1].bbox, BoundingBox::new(70, 20, 80, 12));
}

#[test]
fn empty_data_yields_empty_text_and_no_tokens() {
    let (text, tokens) = tokens_from_ocr_rows(&[]);
    assert_eq!(text, "");
    assert!(tokens.is_empty());
}
