use gem5rs::memory::ReadData;

#[test]
fn read_data_owns_arbitrary_length_byte_sequences() {
    for length in [0, 1, 4, 8, 16, 17, 31, 32, 4096] {
        let mut source: Vec<_> = (0..length).map(|i| (i % 251) as u8).collect();
        let expected = source.clone();
        let data = ReadData::from(source.as_slice());
        source.fill(0xff);
        assert_eq!(data.as_slice(), expected);
        assert_eq!(data.clone().into_vec(), expected);
        assert_eq!(data.into_vec(), expected);
    }
}

#[test]
fn owned_large_read_data_transfers_its_allocation() {
    let mut bytes = Vec::with_capacity(8192);
    bytes.resize(4096, 0xa5);
    let allocation = bytes.as_ptr();
    let data = ReadData::from(bytes);
    assert_eq!(data.as_ptr(), allocation);
    let bytes = data.into_vec();
    assert_eq!(bytes.as_ptr(), allocation);
    assert_eq!(bytes, vec![0xa5; 4096]);
}
