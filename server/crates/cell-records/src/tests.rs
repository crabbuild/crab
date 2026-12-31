use super::*;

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
fn malformed_fields_do_not_decode_as_successful_records() {
    assert!(matches!(RecordEncoder::new(0), Err(RecordError::Limit)));
    assert!(matches!(
        RecordDecoder::new(&[1, 2], 1),
        Err(RecordError::Limit)
    ));
    for row in [b"\0\0\0".as_slice(), b"\0\0\0\x02a"] {
        let mut input = RecordDecoder::new(row, 8).unwrap();
        assert!(matches!(
            input.read_bytes(),
            Err(RecordError::Invalid("truncated value"))
        ));
    }
    let mut input = RecordDecoder::new(b"\0\0\0\x01\xff", 5).unwrap();
    assert!(matches!(input.read_text(), Err(RecordError::Utf8(_))));
    let mut input = RecordDecoder::new(&[2, 1], 2).unwrap();
    assert!(matches!(
        Option::<u8>::decode(&mut input),
        Err(RecordError::Invalid("invalid optional value tag"))
    ));
    assert!(matches!(
        input.finish(),
        Err(RecordError::Invalid("trailing bytes"))
    ));
}
