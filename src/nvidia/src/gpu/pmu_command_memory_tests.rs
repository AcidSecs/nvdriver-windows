use super::*;

extern crate std;

#[test]
fn first_fit_and_largest_run_match_a_block_scan() {
    for occupied in 0..=255u128 {
        let mut memory = CommandMemory::new(0x400, 8 * BLOCK_BYTES).unwrap();
        memory.occupied = occupied;
        memory.starts = occupied;
        memory.refresh_largest_run();
        let mut largest = 0;
        for needed in 1..=8 {
            let first =
                (0..=8 - needed).find(|&i| (i..i + needed).all(|bit| occupied & (1 << bit) == 0));
            let result = memory.allocate((needed * BLOCK_BYTES) as u16);
            if let Some(i) = first {
                largest = needed;
                let offset = 0x400 + i * BLOCK_BYTES;
                assert_eq!(result, Allocation::Allocated { offset });
                memory.release(offset).unwrap();
                assert_eq!(memory.occupied, occupied);
            } else {
                assert_eq!(result, Allocation::Pending);
            }
        }
        assert_eq!(memory.largest_free_bytes(), largest * BLOCK_BYTES);
    }
}

#[test]
fn free_runs_cover_the_full_width_and_last_block() {
    let mut memory = CommandMemory::new(0, 4096).unwrap();
    assert_eq!(memory.allocate(4096), Allocation::Allocated { offset: 0 });
    assert_eq!(memory.largest_free_bytes(), 0);
    memory.release(0).unwrap();
    assert_eq!(memory.allocate(4064), Allocation::Allocated { offset: 0 });
    assert_eq!(memory.largest_free_bytes(), 32);
    assert_eq!(memory.allocate(1), Allocation::Allocated { offset: 4064 });
    assert_eq!(CommandMemory::new(0, 0).unwrap().free_runs().next(), None);
}

#[test]
fn fragmented_space_and_duplicate_release() {
    let mut memory = CommandMemory::new(0x400, 128).unwrap();
    for offset in [0x400, 0x420, 0x440, 0x460] {
        assert_eq!(memory.allocate(20), Allocation::Allocated { offset });
    }
    assert_eq!(memory.release(0x400), Ok(()));
    assert_eq!(memory.release(0x440), Ok(()));
    assert_eq!(memory.release(0x440), Err(INVALID_STATE));
    assert_eq!(memory.largest_free_bytes(), 32);
    assert_eq!(memory.allocate(33), Allocation::Pending);
    assert_eq!(memory.release(0x420), Ok(()));
    assert_eq!(memory.allocate(64), Allocation::Allocated { offset: 0x400 });
    assert_eq!(memory.release(0x420), Err(INVALID_STATE));
    assert_eq!(memory.release(0x400), Ok(()));
}

#[test]
#[ignore = "requires the original legacy PMU allocator transcript"]
fn compare_original_pmu_command_memory() {
    let path = std::env::var_os("NV_RS_PMU_COMMAND_MEMORY_ORACLE").unwrap();
    let data = std::fs::read_to_string(path).unwrap();
    let mut memory = None;
    let mut count = 0;
    for line in data.lines() {
        let mut fields = line.split_whitespace();
        let action = fields.next().unwrap();
        let mut number = || u32::from_str_radix(fields.next().unwrap(), 16).unwrap();
        match action {
            "init" => {
                let offset = number();
                let bytes = number();
                let status = number();
                let result = CommandMemory::new(offset, bytes);
                assert_eq!(
                    result.as_ref().err().map_or(0, |err| err.0),
                    status,
                    "{line}"
                );
                memory = result.ok();
            }
            "alloc" => {
                let bytes = number() as u16;
                let done = number();
                let status = number();
                let offset = number();
                let expected = match (done, status) {
                    (1, 0) => Allocation::Allocated { offset },
                    (0, 0x51) => Allocation::Pending,
                    (1, _) => Allocation::Rejected(NvStatus(status)),
                    _ => panic!("unexpected original callback result {line}"),
                };
                assert_eq!(memory.as_mut().unwrap().allocate(bytes), expected, "{line}");
            }
            "free" => {
                let offset = number();
                let status = number();
                let result = memory.as_mut().unwrap().release(offset);
                assert_eq!(result.err().map_or(0, |err| err.0), status, "{line}");
            }
            _ => panic!("invalid oracle line {line}"),
        }
        assert_eq!(
            memory.as_ref().map_or(0, CommandMemory::largest_free_bytes),
            number(),
            "{line}"
        );
        count += 1;
    }
    assert_eq!(count, 2012);
}
