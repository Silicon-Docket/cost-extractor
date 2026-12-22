mod common;

use cost_extractor::handwriting;
use std::fs;

#[test]
fn no_model_directory_means_unavailable() {
    let dir = common::temp_dir();
    assert!(!handwriting::model_files_present(
        &dir.path().join("absent")
    ));
}

#[test]
fn model_dir_ends_with_trocr() {
    assert_eq!(handwriting::get_model_dir().file_name().unwrap(), "trocr");
}

#[test]
fn reading_never_panics_regardless_of_model_presence() {
    let image = image::RgbImage::from_pixel(60, 20, image::Rgb([255, 255, 255]));
    let _ = handwriting::read_line(&image);
}

#[test]
fn complete_model_directory_required_files_are_listed() {
    assert_eq!(handwriting::REQUIRED_FILES.len(), 3);
    assert!(handwriting::REQUIRED_FILES.contains(&"tokenizer.json"));
    assert!(handwriting::REQUIRED_FILES.contains(&"encoder_model_quantized.onnx"));
    assert!(handwriting::REQUIRED_FILES.contains(&"decoder_model_quantized.onnx"));
}

#[test]
fn a_second_opinion_that_matches_is_not_a_disagreement() {
    assert!(!handwriting::disagrees("$940.00", Some("$940.00")));
}

#[test]
fn differences_in_spacing_and_symbols_are_not_a_disagreement() {
    assert!(!handwriting::disagrees("$940.00", Some("S 940. 00")));
    assert!(!handwriting::disagrees("$1,245.00", Some("1245.00")));
}

#[test]
fn a_different_number_is_a_disagreement() {
    assert!(handwriting::disagrees("$440.00", Some("$940.00")));
}

#[test]
fn an_absent_second_opinion_is_not_a_disagreement() {
    assert!(!handwriting::disagrees("$440.00", None));
    assert!(!handwriting::disagrees("$440.00", Some("")));
}

#[test]
fn a_spurious_leading_digit_is_not_a_disagreement() {
    assert!(!handwriting::disagrees("$340.00", Some("5340. 00")));
    assert!(!handwriting::disagrees("$1,245.00", Some("81,245.00")));
}

#[test]
fn a_real_difference_behind_a_spurious_digit_still_disagrees() {
    assert!(handwriting::disagrees("$440.00", Some("5940 00")));
}

#[test]
fn a_spurious_digit_is_only_forgiven_at_the_front() {
    assert!(handwriting::disagrees("$340.00", Some("340.005")));
}

#[test]
fn only_one_leading_digit_is_forgiven() {
    assert!(handwriting::disagrees("$340.00", Some("5534000")));
}

#[test]
fn tests_reset_cache_does_not_panic() {
    handwriting::reset_cache();
    let _ = fs::metadata(handwriting::get_model_dir());
}

#[test]
fn a_directory_missing_its_weights_is_not_available() {
    let dir = common::temp_dir();
    let model_dir = dir.path().join("trocr");
    fs::create_dir(&model_dir).unwrap();
    fs::write(model_dir.join("tokenizer.json"), "{}").unwrap();
    assert!(!handwriting::model_files_present(&model_dir));
}

#[test]
fn a_complete_model_directory_reads_as_available() {
    let dir = common::temp_dir();
    let model_dir = dir.path().join("trocr");
    fs::create_dir(&model_dir).unwrap();
    for name in handwriting::REQUIRED_FILES {
        fs::write(model_dir.join(name), b"stub").unwrap();
    }
    assert!(handwriting::model_files_present(&model_dir));
}

#[test]
fn no_model_directory_means_unavailable_in_that_dir() {
    let dir = common::temp_dir();
    assert!(!handwriting::model_files_present(
        &dir.path().join("absent")
    ));
}

#[cfg(feature = "handwriting")]
#[test]
fn the_model_produces_a_reading_for_a_rendered_amount_image() {
    if !handwriting::is_available() {
        eprintln!("skipping handwriting inference: vendor/trocr/ not populated");
        return;
    }
    let image = common::draw_text_image(700, 140, "$340.00", 20, 20, 64.0);
    let reading = handwriting::read_line(&image);
    eprintln!("handwriting model reading: {reading:?}");
    assert!(
        reading.is_some(),
        "expected the ONNX model to produce a reading"
    );
}
