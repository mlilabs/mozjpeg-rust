//! Decoding a region of a JPEG without the data around it, by its restart markers.
//!
//! The entropy-coded data of a baseline JPEG with restart markers consists of segments that can
//! be decoded independently. If the segments line up with the MCU rows, the segments covering a
//! rectangle of the image form a JPEG of their own: the header with the size of the rectangle,
//! followed by these segments with renumbered restart markers. [`DecompressBuilder::from_region`]
//! decodes such a JPEG, read directly from the original data.
//!
//! Write the restart markers with [`Compress::set_restart_interval`](crate::Compress::set_restart_interval)
//! (a divisor of the number of MCUs per row) or
//! [`Compress::set_restart_in_rows`](crate::Compress::set_restart_in_rows).
//!
//! For JPEGs without suitable restart markers,
//! [`DecompressStarted::crop_scanline`](crate::decompress::DecompressStarted::crop_scanline) and
//! [`DecompressStarted::skip_scanlines`](crate::decompress::DecompressStarted::skip_scanlines)
//! decode a region too, but they still read and entropy-decode the whole image up to its end.
//!
//! ```rust,no_run
//! # use mozjpeg::{DecompressBuilder, region::{Region, RestartIndex}};
//! # fn t(jpeg: &[u8]) -> std::io::Result<()> {
//! let index = RestartIndex::new(jpeg)?;
//! let wanted = Region { x: 1800, y: 1200, width: 1024, height: 1024 };
//! // The region decoded: `wanted` widened to whole segments.
//! let decoded = index.aligned(wanted);
//! let mut dec = DecompressBuilder::new().from_region(&index, wanted)?.rgb()?;
//! let pixels: Vec<[u8; 3]> = dec.read_scanlines()?;
//! # Ok(()) }
//! ```

use crate::decompress::{Decompress, DecompressBuilder};
use std::fmt;
use std::io::{self, BufRead, Read};
use std::ops::Range;

const SOI: u8 = 0xD8;
const EOI: u8 = 0xD9;
const SOS: u8 = 0xDA;
const DRI: u8 = 0xDD;
const DNL: u8 = 0xDC;
const RST0: u8 = 0xD0;
/// Baseline and extended sequential DCT with Huffman coding.
const SOF_SEQUENTIAL: [u8; 2] = [0xC0, 0xC1];
/// The other frame types: progressive, lossless, hierarchical and arithmetic coding.
const SOF_OTHER: [u8; 11] = [0xC2, 0xC3, 0xC5, 0xC6, 0xC7, 0xC9, 0xCA, 0xCB, 0xCD, 0xCE, 0xCF];

/// The restart segments of a JPEG, by their position in the image; borrows the JPEG.
///
/// Requires a sequential (baseline or extended) JPEG with Huffman coding, a single scan
/// containing all components, and restart markers whose segments line up with the MCU rows:
/// each segment lies within one MCU row, or spans whole MCU rows.
#[derive(Clone)]
pub struct RestartIndex<'jpeg> {
    jpeg: &'jpeg [u8],
    width: usize,
    height: usize,
    mcu: (usize, usize),
    segment: (usize, usize),
    grid: (usize, usize),
    /// End of the SOS header: the bytes up to it are the header of a region.
    header_end: usize,
    /// Position of the image height and width in the frame header.
    size_at: usize,
    /// Entropy-coded data of each segment, row by row, without the markers.
    segments: Vec<Range<usize>>,
}

/// A rectangle of an image in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Region {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

impl fmt::Debug for RestartIndex<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RestartIndex")
            .field("jpeg_len", &self.jpeg.len())
            .field("width", &self.width)
            .field("height", &self.height)
            .field("mcu", &self.mcu)
            .field("segment", &self.segment)
            .field("grid", &self.grid)
            .finish_non_exhaustive()
    }
}

impl<'jpeg> RestartIndex<'jpeg> {
    /// Reads the structure of the JPEG `jpeg`, see [`RestartIndex`] for the requirements.
    pub fn new(jpeg: &'jpeg [u8]) -> io::Result<Self> {
        let mut pos = marker_at(jpeg, 0).filter(|&(m, _)| m == SOI).ok_or_else(|| invalid("no JPEG"))?.1;
        let mut frame = None;
        let mut interval = 0;
        let (header_end, scan_components) = loop {
            let (m, at) = marker_at(jpeg, pos).ok_or_else(|| invalid("no scan"))?;
            let len = usize::from(u16::from_be_bytes(read::<2>(jpeg, at)?));
            let data = jpeg.get(at + 2..at + len).ok_or_else(|| invalid("truncated marker segment"))?;
            if SOF_SEQUENTIAL.contains(&m) {
                frame = Some(Frame::parse(data, at + 2)?);
            } else if SOF_OTHER.contains(&m) {
                return Err(unsupported("only sequential JPEGs with Huffman coding are supported"));
            } else if m == DRI {
                interval = usize::from(u16::from_be_bytes(read::<2>(data, 0)?));
            } else if m == SOS {
                break (at + len, usize::from(*data.first().ok_or_else(|| invalid("empty scan header"))?));
            }
            pos = at + len;
        };
        let frame = frame.ok_or_else(|| invalid("no frame header before the scan"))?;
        if frame.height == 0 {
            return Err(unsupported("image height in a DNL marker is not supported"));
        }
        if scan_components != frame.sampling.len() {
            return Err(unsupported("only single scans containing all components are supported"));
        }
        if interval == 0 {
            return Err(unsupported("the image has no restart markers"));
        }

        // A single component is coded in blocks of 8×8 pixels whatever its sampling factors.
        let mcu = if frame.sampling.len() == 1 {
            (8, 8)
        } else {
            let max = |f: fn(&(u8, u8)) -> u8| usize::from(frame.sampling.iter().map(f).max().unwrap_or(1));
            (8 * max(|s| s.0), 8 * max(|s| s.1))
        };
        let mcus = (div_ceil(frame.width, mcu.0), div_ceil(frame.height, mcu.1));
        let (segment_mcus, grid) = if mcus.0 % interval == 0 {
            ((interval, 1), (mcus.0 / interval, mcus.1))
        } else if interval % mcus.0 == 0 {
            let rows = interval / mcus.0;
            ((mcus.0, rows), (1, div_ceil(mcus.1, rows)))
        } else {
            return Err(unsupported("the restart segments do not line up with the MCU rows"));
        };

        let segments = segments(jpeg, header_end)?;
        if segments.len() != grid.0 * grid.1 {
            return Err(invalid("number of restart segments does not match the image size"));
        }

        Ok(Self {
            jpeg,
            width: frame.width,
            height: frame.height,
            mcu,
            segment: (segment_mcus.0 * mcu.0, segment_mcus.1 * mcu.1),
            grid,
            header_end,
            size_at: frame.size_at,
            segments,
        })
    }

    /// Width and height of the image.
    #[must_use]
    pub fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    /// Width and height of a segment in pixels; those of the last column and row are clipped to
    /// the image.
    #[must_use]
    pub fn segment_size(&self) -> (usize, usize) {
        self.segment
    }

    /// Width and height of an MCU in pixels.
    #[must_use]
    pub fn mcu_size(&self) -> (usize, usize) {
        self.mcu
    }

    /// The smallest rectangle of whole segments that contains `region`: the region that
    /// [`DecompressBuilder::from_region`] decodes for it.
    ///
    /// Panics if `region` is empty or not within the image.
    #[track_caller]
    #[must_use]
    pub fn aligned(&self, region: Region) -> Region {
        let (columns, rows) = self.segment_range(region);
        let x = columns.start * self.segment.0;
        let y = rows.start * self.segment.1;
        Region {
            x,
            y,
            width: (columns.end * self.segment.0).min(self.width) - x,
            height: (rows.end * self.segment.1).min(self.height) - y,
        }
    }

    /// The columns and rows of the segments covering `region`.
    #[track_caller]
    fn segment_range(&self, Region { x, y, width, height }: Region) -> (Range<usize>, Range<usize>) {
        assert!(width > 0 && height > 0, "empty region");
        assert!(x + width <= self.width && y + height <= self.height,
            "region {width}x{height} at ({x}, {y}) outside of the image of {}x{}", self.width, self.height);
        (x / self.segment.0..div_ceil(x + width, self.segment.0), y / self.segment.1..div_ceil(y + height, self.segment.1))
    }
}

impl<'markers> DecompressBuilder<'markers> {
    /// Decodes the region of the JPEG of `index` that consists of its segments covering `region`,
    /// that is [`index.aligned(region)`](RestartIndex::aligned).
    ///
    /// Only the data of these segments is read. With fancy upsampling of subsampled chroma, the
    /// pixels at the borders of the decoded region that are not borders of the image can differ
    /// slightly from those of a full decode.
    ///
    /// Panics if `region` is empty or not within the image.
    #[track_caller]
    pub fn from_region<'jpeg>(self, index: &RestartIndex<'jpeg>, region: Region)
    -> io::Result<Decompress<RegionReader<'jpeg>>> {
        let (columns, rows) = index.segment_range(region);
        let region = index.aligned(region);

        let jpeg = index.jpeg;
        let mut header = jpeg[..index.header_end].to_vec();
        let size = |v: usize| u16::try_from(v).expect("size of a JPEG").to_be_bytes();
        header[index.size_at..index.size_at + 2].copy_from_slice(&size(region.height));
        header[index.size_at + 2..index.size_at + 4].copy_from_slice(&size(region.width));
        let segments = rows
            .flat_map(|row| columns.clone().map(move |column| row * index.grid.0 + column))
            .map(|i| &jpeg[index.segments[i].clone()])
            .collect();

        let reader = RegionReader { header, segments, part: Part::Header, pos: 0 };
        self.from_reader(reader)
    }
}

/// Reads the JPEG of a region, see [`DecompressBuilder::from_region`].
pub struct RegionReader<'jpeg> {
    header: Vec<u8>,
    segments: Vec<&'jpeg [u8]>,
    part: Part,
    pos: usize,
}

/// Part of the JPEG of a region.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Header,
    Segment(usize),
    /// Restart marker after the segment.
    Restart(usize),
    Eoi,
    End,
}

impl RegionReader<'_> {
    fn current(&self) -> &[u8] {
        const RESTART: [[u8; 2]; 8] = [
            [0xFF, RST0], [0xFF, RST0 + 1], [0xFF, RST0 + 2], [0xFF, RST0 + 3],
            [0xFF, RST0 + 4], [0xFF, RST0 + 5], [0xFF, RST0 + 6], [0xFF, RST0 + 7],
        ];
        match self.part {
            Part::Header => &self.header,
            Part::Segment(i) => self.segments[i],
            Part::Restart(i) => &RESTART[i % 8],
            Part::Eoi => &[0xFF, EOI],
            Part::End => &[],
        }
    }

    fn next_part(&self) -> Part {
        let last = self.segments.len() - 1;
        match self.part {
            Part::Header => Part::Segment(0),
            Part::Segment(i) if i < last => Part::Restart(i),
            Part::Segment(_) => Part::Eoi,
            Part::Restart(i) => Part::Segment(i + 1),
            Part::Eoi | Part::End => Part::End,
        }
    }
}

impl BufRead for RegionReader<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        while self.part != Part::End && self.pos == self.current().len() {
            self.part = self.next_part();
            self.pos = 0;
        }
        Ok(&self.current()[self.pos..])
    }

    fn consume(&mut self, amt: usize) {
        self.pos += amt;
    }
}

impl Read for RegionReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = {
            let available = self.fill_buf()?;
            let n = available.len().min(buf.len());
            buf[..n].copy_from_slice(&available[..n]);
            n
        };
        self.consume(n);
        Ok(n)
    }
}

/// The frame header.
struct Frame {
    width: usize,
    height: usize,
    /// Horizontal and vertical sampling factor of each component.
    sampling: Vec<(u8, u8)>,
    /// Position of the image height and width in the file.
    size_at: usize,
}

impl Frame {
    /// Parses the frame header `data` (after its length), which is at `at` in the file.
    fn parse(data: &[u8], at: usize) -> io::Result<Self> {
        let [_precision, h1, h0, w1, w0, n] = read::<6>(data, 0)?;
        let sampling = (0..usize::from(n))
            .map(|i| read::<3>(data, 6 + 3 * i).map(|[_id, hv, _table]| (hv >> 4, hv & 15)))
            .collect::<io::Result<_>>()?;
        Ok(Self {
            width: usize::from(u16::from_be_bytes([w1, w0])),
            height: usize::from(u16::from_be_bytes([h1, h0])),
            sampling,
            size_at: at + 1,
        })
    }
}

/// The marker at `pos` (after optional fill bytes) and the position after it.
fn marker_at(jpeg: &[u8], mut pos: usize) -> Option<(u8, usize)> {
    if *jpeg.get(pos)? != 0xFF {
        return None;
    }
    while *jpeg.get(pos)? == 0xFF {
        pos += 1;
    }
    Some((jpeg[pos], pos + 1))
}

/// The entropy-coded segments of the scan starting at `start`, up to the first marker other
/// than a restart marker, checking the numbering of the restart markers.
fn segments(jpeg: &[u8], start: usize) -> io::Result<Vec<Range<usize>>> {
    let mut segments = Vec::new();
    let mut segment_start = start;
    let mut pos = start;
    loop {
        let Some(offset) = jpeg[pos..].iter().position(|&b| b == 0xFF) else {
            // Without EOI, as libjpeg accepts it.
            segments.push(segment_start..jpeg.len());
            return Ok(segments);
        };
        let end = pos + offset;
        let mut next = end;
        while jpeg.get(next) == Some(&0xFF) {
            next += 1;
        }
        match jpeg.get(next) {
            Some(0) => pos = next + 1,
            Some(&m) if (RST0..RST0 + 8).contains(&m) => {
                if usize::from(m - RST0) != segments.len() % 8 {
                    return Err(invalid("restart markers out of order"));
                }
                segments.push(segment_start..end);
                segment_start = next + 1;
                pos = segment_start;
            }
            Some(&DNL) => return Err(unsupported("DNL markers are not supported")),
            Some(&SOS) => return Err(unsupported("only single scans are supported")),
            _ => {
                segments.push(segment_start..end);
                return Ok(segments);
            }
        }
    }
}

/// `a / b` rounded up (`usize::div_ceil` needs a newer Rust).
fn div_ceil(a: usize, b: usize) -> usize {
    (a + b - 1) / b
}

fn read<const N: usize>(data: &[u8], at: usize) -> io::Result<[u8; N]> {
    data.get(at..at + N).and_then(|b| b.try_into().ok()).ok_or_else(|| invalid("truncated JPEG"))
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

fn unsupported(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, msg)
}
