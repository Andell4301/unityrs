//! Versioned vertex channels, interleaved streams, and component decoding.

use super::*;

impl Mesh {
    pub(super) fn read_vertex_data(
        &mut self,
        root: &Value,
        byte_order: ByteOrder,
        streamed_vertex_data: Option<&[u8]>,
    ) -> Result<()> {
        let Some(vertex_data) = root.get("m_VertexData") else {
            return Ok(());
        };
        if matches!(vertex_data, Value::Null) {
            return Ok(());
        }
        ensure_struct(vertex_data, "VertexData")?;
        let vertex_count = required_usize(vertex_data, "m_VertexCount", "mesh vertex count")?;
        check_limit("mesh vertex count", vertex_count, self.limits.max_array_len)?;
        let (channels, streams) = if self.version.major < 4 {
            let streams = parse_legacy_streams(vertex_data)?;
            let channels = derive_legacy_channels(&streams, &self.version)?;
            (channels, streams)
        } else if self.version.major == 4 {
            (
                parse_channels(vertex_data, self.limits)?,
                parse_stream_array(vertex_data, self.limits)?,
            )
        } else {
            let channels = parse_channels(vertex_data, self.limits)?;
            let streams = derive_streams(&channels, vertex_count, &self.version, self.limits)?;
            (channels, streams)
        };
        self.channels = channels;
        self.streams = streams;

        let inline_data = vertex_data
            .get("m_DataSize")
            .map(borrow_value_bytes)
            .transpose()?
            .flatten()
            .unwrap_or(Cow::Borrowed(&[]));
        let vertex_bytes = if let Some(streamed) = streamed_vertex_data {
            check_streamed_size(root, streamed)?;
            streamed
        } else {
            if inline_data.is_empty() && has_external_vertex_stream(root) {
                return Err(Error::parse(
                    "mesh vertex data is streamed; resolved bytes were not supplied",
                ));
            }
            inline_data.as_ref()
        };
        check_limit(
            "mesh vertex data size",
            vertex_bytes.len(),
            self.limits.max_input_size,
        )?;
        if vertex_count == 0 || vertex_bytes.is_empty() {
            return Ok(());
        }
        self.vertex_count = vertex_count;
        for channel_index in 0..self.channels.len() {
            let channel = self
                .channels
                .get(channel_index)
                .cloned()
                .ok_or_else(|| Error::parse("invalid vertex channel index"))?;
            if channel.dimension == 0 {
                continue;
            }
            let stream = self.streams.get(channel.stream).ok_or_else(|| {
                Error::parse(format!(
                    "vertex channel {channel_index} references missing stream {}",
                    channel.stream
                ))
            })?;
            if channel_index >= 32 || stream.channel_mask & (1_u32 << channel_index) == 0 {
                continue;
            }
            let decoded = decode_vertex_channel(
                vertex_bytes,
                vertex_count,
                &channel,
                stream,
                &self.version,
                byte_order,
            )?;
            self.assign_vertex_channel(channel_index, decoded)?;
        }
        Ok(())
    }

    fn assign_vertex_channel(
        &mut self,
        channel_index: usize,
        decoded: DecodedChannel<'_>,
    ) -> Result<()> {
        if self.version.major >= 2018 {
            match channel_index {
                0 => self.vertices = decoded.to_vec3("vertices")?,
                1 => self.normals = decoded.to_vec3("normals")?,
                2 => self.tangents = decoded.to_vec4("tangents")?,
                3 => self.colors = decoded.to_vec4("colors")?,
                4..=11 => {
                    self.set_uv_channel(channel_index - 4, decoded.to_attribute()?)?;
                }
                // Unity may serialize fewer than four influences. The public
                // Mesh representation remains fixed-width, so unused slots are
                // zero-filled instead of rejecting valid short channels.
                12 => self.bone_weights = decoded.to_padded_vec4("bone weights")?,
                13 => self.bone_indices = decoded.to_padded_u32_vec4("bone indices")?,
                _ => {
                    return Err(Error::unsupported(format!(
                        "mesh vertex channel {channel_index}"
                    )));
                }
            }
        } else {
            match channel_index {
                0 => self.vertices = decoded.to_vec3("vertices")?,
                1 => self.normals = decoded.to_vec3("normals")?,
                2 => self.colors = decoded.to_vec4("colors")?,
                3 => self.set_uv_channel(0, decoded.to_attribute()?)?,
                4 => self.set_uv_channel(1, decoded.to_attribute()?)?,
                5 if self.version.major >= 5 => {
                    self.set_uv_channel(2, decoded.to_attribute()?)?;
                }
                5 => self.tangents = decoded.to_vec4("tangents")?,
                6 => self.set_uv_channel(3, decoded.to_attribute()?)?,
                7 => self.tangents = decoded.to_vec4("tangents")?,
                _ => {
                    return Err(Error::unsupported(format!(
                        "mesh vertex channel {channel_index}"
                    )));
                }
            }
        }
        Ok(())
    }

    pub(super) fn set_uv_channel(
        &mut self,
        index: usize,
        attribute: VertexAttribute,
    ) -> Result<()> {
        let destination = self.uv_channels.get_mut(index).ok_or_else(|| {
            Error::parse(format!("mesh UV channel index {index} is out of range"))
        })?;
        *destination = Some(attribute);
        Ok(())
    }
}
#[derive(Debug, Clone, Copy)]
enum VertexComponent {
    Float(f32),
    Unsigned(u32),
    Signed(i32),
}

impl VertexComponent {
    fn as_f32(self) -> f32 {
        match self {
            Self::Float(value) => value,
            Self::Unsigned(value) => value as f32,
            Self::Signed(value) => value as f32,
        }
    }

    fn as_u32(self) -> Result<u32> {
        match self {
            Self::Unsigned(value) => Ok(value),
            Self::Signed(value) => u32::try_from(value)
                .map_err(|_| Error::parse(format!("negative vertex component {value}"))),
            Self::Float(value) if value.is_finite() && value >= 0.0 && value.fract() == 0.0 => {
                if f64::from(value) > f64::from(u32::MAX) {
                    Err(Error::parse(format!(
                        "vertex component {value} exceeds u32"
                    )))
                } else {
                    Ok(value as u32)
                }
            }
            Self::Float(value) => Err(Error::parse(format!(
                "vertex component {value} is not an unsigned integer"
            ))),
        }
    }
}

impl DecodedChannel<'_> {
    fn row(&self, vertex: usize) -> Result<[VertexComponent; 4]> {
        let vertex_offset = self
            .stream_offset
            .checked_add(
                vertex
                    .checked_mul(self.stream_stride)
                    .ok_or(Error::Overflow("vertex stream offset"))?,
            )
            .and_then(|offset| offset.checked_add(self.channel_offset))
            .ok_or(Error::Overflow("vertex channel offset"))?;
        let bytes = self
            .data
            .get(vertex_offset..vertex_offset + self.channel_size)
            .ok_or_else(|| Error::parse("vertex channel range is truncated"))?;
        let mut reader = Reader::new(bytes, self.byte_order);
        let mut row = [VertexComponent::Unsigned(0); 4];
        for component in row.iter_mut().take(self.dimension) {
            *component = match self.kind {
                ComponentKind::Float32 => VertexComponent::Float(reader.read_f32()?),
                ComponentKind::Float16 => VertexComponent::Float(reader.read_f16()?),
                ComponentKind::UNorm8 => {
                    VertexComponent::Float(f32::from(reader.read_u8()?) / 255.0)
                }
                ComponentKind::SNorm8 => {
                    VertexComponent::Float((f32::from(reader.read_i8()?) / 127.0).max(-1.0))
                }
                ComponentKind::UNorm16 => {
                    VertexComponent::Float(f32::from(reader.read_u16()?) / 65535.0)
                }
                ComponentKind::SNorm16 => {
                    VertexComponent::Float((f32::from(reader.read_i16()?) / 32767.0).max(-1.0))
                }
                ComponentKind::Unsigned8 => VertexComponent::Unsigned(u32::from(reader.read_u8()?)),
                ComponentKind::Signed8 => VertexComponent::Signed(i32::from(reader.read_i8()?)),
                ComponentKind::Unsigned16 => {
                    VertexComponent::Unsigned(u32::from(reader.read_u16()?))
                }
                ComponentKind::Signed16 => VertexComponent::Signed(i32::from(reader.read_i16()?)),
                ComponentKind::Unsigned32 => VertexComponent::Unsigned(reader.read_u32()?),
                ComponentKind::Signed32 => VertexComponent::Signed(reader.read_i32()?),
            };
        }
        Ok(row)
    }

    fn to_vec3(&self, kind: &str) -> Result<Vec<[f32; 3]>> {
        if self.dimension < 3 {
            return Err(Error::parse(format!(
                "mesh {kind} channel has dimension {}",
                self.dimension
            )));
        }
        let mut output = reserve_vec(self.vertex_count, "mesh vector attribute")?;
        for vertex in 0..self.vertex_count {
            let [x, y, z, _] = self.row(vertex)?;
            output.push([x.as_f32(), y.as_f32(), z.as_f32()]);
        }
        Ok(output)
    }

    fn to_vec4(&self, kind: &str) -> Result<Vec<[f32; 4]>> {
        if self.dimension < 4 {
            return Err(Error::parse(format!(
                "mesh {kind} channel has dimension {}",
                self.dimension
            )));
        }
        let mut output = reserve_vec(self.vertex_count, "mesh vector attribute")?;
        for vertex in 0..self.vertex_count {
            output.push(self.row(vertex)?.map(VertexComponent::as_f32));
        }
        Ok(output)
    }

    pub(super) fn to_padded_vec4(&self, kind: &str) -> Result<Vec<[f32; 4]>> {
        if !(1..=4).contains(&self.dimension) {
            return Err(Error::parse(format!(
                "mesh {kind} channel has dimension {}",
                self.dimension
            )));
        }
        let mut output = reserve_vec(self.vertex_count, "mesh padded vector attribute")?;
        for vertex in 0..self.vertex_count {
            let row = self.row(vertex)?;
            let mut padded = [0.0; 4];
            for (destination, source) in padded.iter_mut().zip(row).take(self.dimension) {
                *destination = source.as_f32();
            }
            output.push(padded);
        }
        Ok(output)
    }

    pub(super) fn to_padded_u32_vec4(&self, kind: &str) -> Result<Vec<[u32; 4]>> {
        if !(1..=4).contains(&self.dimension) {
            return Err(Error::parse(format!(
                "mesh {kind} channel has dimension {}",
                self.dimension
            )));
        }
        let mut output = reserve_vec(self.vertex_count, "mesh padded integer attribute")?;
        for vertex in 0..self.vertex_count {
            let row = self.row(vertex)?;
            let mut padded = [0; 4];
            for (destination, source) in padded.iter_mut().zip(row).take(self.dimension) {
                *destination = source.as_u32()?;
            }
            output.push(padded);
        }
        Ok(output)
    }

    fn to_attribute(&self) -> Result<VertexAttribute> {
        if !(1..=4).contains(&self.dimension) {
            return Err(Error::parse(format!(
                "vertex attribute dimension {} is invalid",
                self.dimension
            )));
        }
        let mut values = reserve_vec(self.vertex_count, "mesh vertex attribute")?;
        for vertex in 0..self.vertex_count {
            values.push(self.row(vertex)?.map(VertexComponent::as_f32));
        }
        Ok(VertexAttribute {
            dimension: self.dimension,
            values,
        })
    }
}

impl ComponentKind {
    fn size(self) -> usize {
        match self {
            Self::UNorm8 | Self::SNorm8 | Self::Unsigned8 | Self::Signed8 => 1,
            Self::Float16 | Self::UNorm16 | Self::SNorm16 | Self::Unsigned16 | Self::Signed16 => 2,
            Self::Float32 | Self::Unsigned32 | Self::Signed32 => 4,
        }
    }
}

fn vertex_component_kind(format: i32, version: &UnityVersion) -> Result<ComponentKind> {
    let kind = if version.major < 2017 {
        match format {
            0 => ComponentKind::Float32,
            1 => ComponentKind::Float16,
            2 => ComponentKind::UNorm8,
            3 => ComponentKind::Unsigned8,
            4 => ComponentKind::Unsigned32,
            _ => {
                return Err(Error::unsupported(format!(
                    "pre-2017 vertex channel format {format}"
                )));
            }
        }
    } else if version.major < 2019 {
        match format {
            0 => ComponentKind::Float32,
            1 => ComponentKind::Float16,
            2 | 3 => ComponentKind::UNorm8,
            4 => ComponentKind::SNorm8,
            5 => ComponentKind::UNorm16,
            6 => ComponentKind::SNorm16,
            7 => ComponentKind::Unsigned8,
            8 => ComponentKind::Signed8,
            9 => ComponentKind::Unsigned16,
            10 => ComponentKind::Signed16,
            11 => ComponentKind::Unsigned32,
            12 => ComponentKind::Signed32,
            _ => {
                return Err(Error::unsupported(format!("2017 vertex format {format}")));
            }
        }
    } else {
        match format {
            0 => ComponentKind::Float32,
            1 => ComponentKind::Float16,
            2 => ComponentKind::UNorm8,
            3 => ComponentKind::SNorm8,
            4 => ComponentKind::UNorm16,
            5 => ComponentKind::SNorm16,
            6 => ComponentKind::Unsigned8,
            7 => ComponentKind::Signed8,
            8 => ComponentKind::Unsigned16,
            9 => ComponentKind::Signed16,
            10 => ComponentKind::Unsigned32,
            11 => ComponentKind::Signed32,
            _ => {
                return Err(Error::unsupported(format!("vertex format {format}")));
            }
        }
    };
    Ok(kind)
}

fn decode_vertex_channel<'a>(
    data: &'a [u8],
    vertex_count: usize,
    channel: &ChannelInfo,
    stream: &StreamInfo,
    version: &UnityVersion,
    byte_order: ByteOrder,
) -> Result<DecodedChannel<'a>> {
    let dimension = channel.dimension & 0xf;
    if !(1..=4).contains(&dimension) {
        return Err(Error::parse(format!(
            "vertex channel dimension {dimension} is invalid"
        )));
    }
    let kind = vertex_component_kind(channel.format, version)?;
    let component_size = kind.size();
    let channel_size = dimension
        .checked_mul(component_size)
        .ok_or(Error::Overflow("vertex channel size"))?;
    let within_stride = channel
        .offset
        .checked_add(channel_size)
        .ok_or(Error::Overflow("vertex channel stride range"))?;
    if within_stride > stream.stride {
        return Err(Error::parse(format!(
            "vertex channel range {}..{} exceeds stream stride {}",
            channel.offset, within_stride, stream.stride
        )));
    }
    let required_end = if vertex_count == 0 {
        stream.offset
    } else {
        stream
            .offset
            .checked_add(
                (vertex_count - 1)
                    .checked_mul(stream.stride)
                    .ok_or(Error::Overflow("vertex stream range"))?,
            )
            .and_then(|offset| offset.checked_add(within_stride))
            .ok_or(Error::Overflow("vertex channel data range"))?
    };
    if required_end > data.len() {
        return Err(Error::parse(format!(
            "vertex channel needs bytes through {required_end}, but vertex data has {}",
            data.len()
        )));
    }
    Ok(DecodedChannel {
        dimension,
        data,
        vertex_count,
        stream_offset: stream.offset,
        stream_stride: stream.stride,
        channel_offset: channel.offset,
        channel_size,
        kind,
        byte_order,
    })
}

fn parse_channels(vertex_data: &Value, limits: Limits) -> Result<Vec<ChannelInfo>> {
    let values = vertex_data
        .get_array("m_Channels")
        .ok_or_else(|| Error::parse("VertexData is missing m_Channels"))?;
    check_limit(
        "mesh vertex channel count",
        values.len(),
        limits.max_collection_len,
    )?;
    let mut channels = reserve_vec(values.len(), "mesh vertex channels")?;
    for value in values {
        ensure_struct(value, "ChannelInfo")?;
        channels.push(ChannelInfo {
            stream: required_usize(value, "stream", "vertex channel stream")?,
            offset: required_usize(value, "offset", "vertex channel offset")?,
            format: required_i32(value, "format", "vertex channel format")?,
            dimension: required_usize(value, "dimension", "vertex channel dimension")?,
        });
    }
    Ok(channels)
}

fn parse_stream_array(vertex_data: &Value, limits: Limits) -> Result<Vec<StreamInfo>> {
    let values = vertex_data
        .get_array("m_Streams")
        .ok_or_else(|| Error::parse("VertexData is missing m_Streams"))?;
    check_limit(
        "mesh vertex stream count",
        values.len(),
        limits.max_collection_len,
    )?;
    let mut streams = reserve_vec(values.len(), "mesh vertex streams")?;
    for value in values {
        streams.push(parse_stream(value)?);
    }
    Ok(streams)
}

fn parse_legacy_streams(vertex_data: &Value) -> Result<Vec<StreamInfo>> {
    let mut streams = reserve_vec(4, "legacy mesh vertex streams")?;
    for index in 0..4 {
        let field = format!("m_Streams_{index}_");
        let value = vertex_data
            .get(&field)
            .ok_or_else(|| Error::parse(format!("VertexData is missing {field}")))?;
        streams.push(parse_stream(value)?);
    }
    Ok(streams)
}

fn parse_stream(value: &Value) -> Result<StreamInfo> {
    ensure_struct(value, "StreamInfo")?;
    Ok(StreamInfo {
        channel_mask: required_u32(value, "channelMask", "vertex stream channel mask")?,
        offset: required_usize(value, "offset", "vertex stream offset")?,
        stride: required_usize(value, "stride", "vertex stream stride")?,
        divider_op: value.get_u32("dividerOp").unwrap_or(0),
        frequency: value.get_u32("frequency").unwrap_or(0),
    })
}

fn derive_legacy_channels(
    streams: &[StreamInfo],
    version: &UnityVersion,
) -> Result<Vec<ChannelInfo>> {
    let mut channels = vec![
        ChannelInfo {
            stream: 0,
            offset: 0,
            format: 0,
            dimension: 0,
        };
        6
    ];
    for (stream_index, stream) in streams.iter().enumerate() {
        let mut offset = 0usize;
        for channel_index in 0..6 {
            if stream.channel_mask & (1_u32 << channel_index) == 0 {
                continue;
            }
            let (format, dimension) = match channel_index {
                0 | 1 => (0, 3),
                2 => (2, 4),
                3 | 4 => (0, 2),
                5 => (0, 4),
                _ => return Err(Error::parse("invalid legacy vertex channel")),
            };
            let component_size = vertex_component_kind(format, version)?.size();
            let channel = channels
                .get_mut(channel_index)
                .ok_or_else(|| Error::parse("invalid legacy channel index"))?;
            *channel = ChannelInfo {
                stream: stream_index,
                offset,
                format,
                dimension,
            };
            offset = offset
                .checked_add(
                    dimension
                        .checked_mul(component_size)
                        .ok_or(Error::Overflow("legacy vertex channel size"))?,
                )
                .ok_or(Error::Overflow("legacy vertex channel offset"))?;
        }
    }
    Ok(channels)
}

fn derive_streams(
    channels: &[ChannelInfo],
    vertex_count: usize,
    version: &UnityVersion,
    limits: Limits,
) -> Result<Vec<StreamInfo>> {
    let stream_count = channels
        .iter()
        .map(|channel| channel.stream)
        .max()
        .map_or(0, |maximum| maximum.saturating_add(1));
    check_limit(
        "mesh vertex stream count",
        stream_count,
        limits.max_collection_len,
    )?;
    let mut streams = reserve_vec(stream_count, "mesh vertex streams")?;
    let mut offset = 0usize;
    for stream_index in 0..stream_count {
        let mut channel_mask = 0_u32;
        let mut stride = 0usize;
        for (channel_index, channel) in channels.iter().enumerate() {
            if channel.stream != stream_index || channel.dimension == 0 {
                continue;
            }
            if channel_index >= 32 {
                return Err(Error::unsupported(format!(
                    "vertex channel mask index {channel_index}"
                )));
            }
            channel_mask |= 1_u32 << channel_index;
            let component_size = vertex_component_kind(channel.format, version)?.size();
            stride = stride
                .checked_add(
                    (channel.dimension & 0xf)
                        .checked_mul(component_size)
                        .ok_or(Error::Overflow("vertex stream stride"))?,
                )
                .ok_or(Error::Overflow("vertex stream stride"))?;
        }
        streams.push(StreamInfo {
            channel_mask,
            offset,
            stride,
            divider_op: 0,
            frequency: 0,
        });
        offset = offset
            .checked_add(
                vertex_count
                    .checked_mul(stride)
                    .ok_or(Error::Overflow("vertex stream size"))?,
            )
            .ok_or(Error::Overflow("vertex stream offset"))?;
        offset = align_up(offset, 16, "vertex stream alignment")?;
    }
    Ok(streams)
}
