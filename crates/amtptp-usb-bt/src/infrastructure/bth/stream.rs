//! The `BTH_SDP_STREAM_RESPONSE` framing of `IOCTL_BTH_SDP_SERVICE_ATTRIBUTE_SEARCH`: `requiredSize`
//! and `responseSize` (little-endian `ULONG`s), then the attribute list.
//!
//! The lower filter sends `HidBth`'s search down with its own large buffer, takes the attribute list
//! out of the complete response ([`sdp_response_stream`]), augments it, and answers `HidBth` the way
//! the Bluetooth stack does ([`write_sdp_response`]), so both of `HidBth`'s calls (the size probe and
//! the read) see the same, exact size.

/// `BTH_SDP_STREAM_RESPONSE` header: `requiredSize` and `responseSize`.
pub const SDP_STREAM_HEADER_LEN: usize = 8;

fn read_u32(bytes: &[u8], at: usize) -> Option<usize> {
    let field = bytes.get(at..at.checked_add(4)?)?;
    usize::try_from(u32::from_le_bytes(field.try_into().ok()?)).ok()
}

fn write_u32(bytes: &mut [u8], at: usize, value: usize) -> Option<()> {
    let value = u32::try_from(value).ok()?;
    bytes
        .get_mut(at..at.checked_add(4)?)?
        .copy_from_slice(&value.to_le_bytes());
    Some(())
}

/// The attribute list of a complete search response, `response` being the bytes the search returned:
/// `responseSize` equals `requiredSize`, is not 0, and every byte of the list was returned. `None`
/// for anything else (the filter then forwards `HidBth`'s request unchanged).
#[must_use]
pub fn sdp_response_stream(response: &[u8]) -> Option<&[u8]> {
    let required = read_u32(response, 0)?;
    let size = read_u32(response, 4)?;
    if size == 0 || size != required {
        return None;
    }
    response.get(SDP_STREAM_HEADER_LEN..SDP_STREAM_HEADER_LEN.checked_add(size)?)
}

/// Writes the response for the attribute list `stream` into `out` the way the Bluetooth stack
/// answers: `requiredSize` is the list's length; when the whole list fits, `responseSize` is its
/// length and the list follows; otherwise `responseSize` is 0 and as much of the list as fits
/// follows. Returns the request's `Information`: the bytes written (`8 + size`), or all of `out` when
/// the list did not fit. `None`, with nothing written, when `out` cannot hold the header or the
/// length does not fit a `ULONG`.
pub fn write_sdp_response(stream: &[u8], out: &mut [u8]) -> Option<usize> {
    let size = stream.len();
    let whole = SDP_STREAM_HEADER_LEN.checked_add(size)?;
    if out.len() < SDP_STREAM_HEADER_LEN || u32::try_from(size).is_err() {
        return None;
    }
    write_u32(out, 0, size)?;
    if out.len() >= whole {
        write_u32(out, 4, size)?;
        out.get_mut(SDP_STREAM_HEADER_LEN..whole)?
            .copy_from_slice(stream);
        Some(whole)
    } else {
        write_u32(out, 4, 0)?;
        let room = out.len() - SDP_STREAM_HEADER_LEN;
        if let (Some(dst), Some(src)) = (out.get_mut(SDP_STREAM_HEADER_LEN..), stream.get(..room)) {
            dst.copy_from_slice(src);
        }
        Some(out.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_complete_response_yields_its_list() {
        let response = [3, 0, 0, 0, 3, 0, 0, 0, 0x35, 0x01, 0x09, 0xEE];
        assert_eq!(
            sdp_response_stream(&response),
            Some(&[0x35, 0x01, 0x09][..])
        );
        // Sizes that disagree, a zero size, a list cut short, a short header.
        assert_eq!(sdp_response_stream(&[3, 0, 0, 0, 2, 0, 0, 0, 1, 2]), None);
        assert_eq!(sdp_response_stream(&[0; 8]), None);
        assert_eq!(sdp_response_stream(&response[..10]), None);
        assert_eq!(sdp_response_stream(&response[..7]), None);
    }

    #[test]
    fn the_answer_is_whole_or_only_the_size() {
        let stream = [0x35, 0x01, 0x09];
        let mut out = [0xAA_u8; 12];
        assert_eq!(write_sdp_response(&stream, &mut out), Some(11));
        assert_eq!(out, [3, 0, 0, 0, 3, 0, 0, 0, 0x35, 0x01, 0x09, 0xAA]);
        // HidBth's size probe: a 9-byte buffer gets requiredSize, responseSize 0 and the first byte.
        let mut probe = [0xAA_u8; 9];
        assert_eq!(write_sdp_response(&stream, &mut probe), Some(9));
        assert_eq!(probe, [3, 0, 0, 0, 0, 0, 0, 0, 0x35]);
        let mut header_only = [0xAA_u8; 8];
        assert_eq!(write_sdp_response(&stream, &mut header_only), Some(8));
        assert_eq!(header_only, [3, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(write_sdp_response(&stream, &mut [0; 7]), None);
    }
}
