use super::*;
use crate::cells::repository::ReleasePublication;

#[test]
fn stored_fields_use_big_endian_lengths_and_explicit_option_tags() {
    const ROW: &[u8] = b"\x01\x02\x03\x04\x05\x06\x07\x08\x01\0\0\0\x02\xc3\xa9\0";
    let mut input = RecordDecoder::new(ROW, 16).unwrap();
    let number = input.read_u64().unwrap();
    let text = Option::<String>::decode(&mut input).unwrap();
    let absent = Option::<u8>::decode(&mut input).unwrap();
    input.finish().unwrap();
    assert_eq!(number, 0x0102_0304_0506_0708);
    assert_eq!(text.as_deref(), Some("é"));
    assert_eq!(absent, None);

    let mut output = RecordEncoder::new(16).unwrap();
    output.write_u64(number).unwrap();
    text.encode(&mut output).unwrap();
    absent.encode(&mut output).unwrap();
    assert!(matches!(output.write_u8(0), Err(RecordError::Limit)));
    assert_eq!(output.finish(), ROW);
}

#[test]
fn release_publication_round_trips_the_stored_json_bytes() {
    const ROW: &[u8] = b"\0\0\0\x62{\"sealing\":false,\"expected_version\":1,\"result_version\":2,\"title\":\"v2\",\"body\":\"\",\"prerelease\":true}";
    let mut input = RecordDecoder::new(ROW, 102).unwrap();
    let publication = ReleasePublication::decode(&mut input).unwrap();
    input.finish().unwrap();
    assert_eq!(publication.title, "v2");
    let mut output = RecordEncoder::new(102).unwrap();
    publication.encode(&mut output).unwrap();
    assert_eq!(output.finish(), ROW);
}
