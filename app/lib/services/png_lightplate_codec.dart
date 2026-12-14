import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

/// Pure-Dart PNG metadata codec for embedding/extracting Photon Meteor lightplate JSON
/// inside standard PNG `iTXt` chunks (UTF-8, keyword `PhotonMeteorLightplate`).
class PngLightplateCodec {
  PngLightplateCodec._();

  static const String chunkKeyword = 'PhotonMeteorLightplate';

  static const List<int> _pngSignature = <int>[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A,
  ];

  static final List<int> _crcTable = _buildCrcTable();

  static List<int> _buildCrcTable() {
    final table = List<int>.filled(256, 0);
    for (var n = 0; n < 256; n++) {
      var c = n;
      for (var k = 0; k < 8; k++) {
        c = (c & 1) != 0 ? (0xEDB88320 ^ (c >>> 1)) : (c >>> 1);
      }
      table[n] = c & 0xFFFFFFFF;
    }
    return table;
  }

  static int _crc32(List<int> typeBytes, List<int> dataBytes) {
    var c = 0xFFFFFFFF;
    for (final b in typeBytes) {
      c = _crcTable[(c ^ b) & 0xFF] ^ (c >>> 8);
    }
    for (final b in dataBytes) {
      c = _crcTable[(c ^ b) & 0xFF] ^ (c >>> 8);
    }
    return (c ^ 0xFFFFFFFF) & 0xFFFFFFFF;
  }

  static void _writeUint32BE(BytesBuilder out, int value) {
    out.addByte((value >>> 24) & 0xFF);
    out.addByte((value >>> 16) & 0xFF);
    out.addByte((value >>> 8) & 0xFF);
    out.addByte(value & 0xFF);
  }

  static int _readUint32BE(Uint8List bytes, int offset) {
    return ((bytes[offset] & 0xFF) << 24) |
        ((bytes[offset + 1] & 0xFF) << 16) |
        ((bytes[offset + 2] & 0xFF) << 8) |
        (bytes[offset + 3] & 0xFF);
  }

  static bool isPngBytes(Uint8List bytes) {
    if (bytes.length < _pngSignature.length) return false;
    for (var i = 0; i < _pngSignature.length; i++) {
      if (bytes[i] != _pngSignature[i]) return false;
    }
    return true;
  }

  static Uint8List _buildChunk(String type, List<int> data) {
    final typeBytes = ascii.encode(type);
    final crc = _crc32(typeBytes, data);
    final out = BytesBuilder(copy: false);
    _writeUint32BE(out, data.length);
    out.add(typeBytes);
    out.add(data);
    _writeUint32BE(out, crc);
    return out.takeBytes();
  }

  static Uint8List _buildItxtChunk(String keyword, String utf8Text) {
    final payload = BytesBuilder(copy: false);
    payload.add(latin1.encode(keyword));
    payload.addByte(0); // null separator after keyword
    payload.addByte(0); // compression flag: 0 = uncompressed
    payload.addByte(0); // compression method: 0
    payload.addByte(0); // empty language tag + null terminator
    payload.addByte(0); // empty translated keyword + null terminator
    payload.add(utf8.encode(utf8Text));
    return _buildChunk('iTXt', payload.takeBytes());
  }

  static bool _isLightplateItxtChunk(Uint8List data) {
    final kwBytes = latin1.encode(chunkKeyword);
    if (data.length <= kwBytes.length) return false;
    for (var i = 0; i < kwBytes.length; i++) {
      if (data[i] != kwBytes[i]) return false;
    }
    return data[kwBytes.length] == 0;
  }

  /// Embeds [jsonPayload] into [pngBytes] as a standard PNG `iTXt` chunk right before `IEND`.
  /// Replaces any existing `PhotonMeteorLightplate` chunk if present.
  static Uint8List embedJson(Uint8List pngBytes, String jsonPayload) {
    if (!isPngBytes(pngBytes)) {
      throw const FormatException('Invalid PNG signature');
    }
    final out = BytesBuilder(copy: false);
    out.add(_pngSignature);

    final itxtChunk = _buildItxtChunk(chunkKeyword, jsonPayload);
    var inserted = false;
    var offset = _pngSignature.length;

    while (offset + 12 <= pngBytes.length) {
      final length = _readUint32BE(pngBytes, offset);
      final chunkEnd = offset + 12 + length;
      if (chunkEnd > pngBytes.length) {
        throw const FormatException('Truncated PNG chunk');
      }
      final type = ascii.decode(pngBytes.sublist(offset + 4, offset + 8));
      final data = pngBytes.sublist(offset + 8, offset + 8 + length);

      if (type == 'iTXt' && _isLightplateItxtChunk(data)) {
        // Strip previous lightplate chunk to avoid duplicates.
        offset = chunkEnd;
        continue;
      }

      if (type == 'IEND' && !inserted) {
        out.add(itxtChunk);
        inserted = true;
      }

      out.add(pngBytes.sublist(offset, chunkEnd));
      offset = chunkEnd;

      if (type == 'IEND') break;
    }

    if (!inserted) {
      out.add(itxtChunk);
      out.add(_buildChunk('IEND', const <int>[]));
    }
    return out.takeBytes();
  }

  /// Extracts the embedded lightplate JSON from [pngBytes], or returns `null` if absent.
  static String? extractJson(Uint8List pngBytes) {
    if (!isPngBytes(pngBytes)) return null;
    var offset = _pngSignature.length;

    while (offset + 12 <= pngBytes.length) {
      final length = _readUint32BE(pngBytes, offset);
      final chunkEnd = offset + 12 + length;
      if (chunkEnd > pngBytes.length) return null;

      final type = ascii.decode(pngBytes.sublist(offset + 4, offset + 8));
      if (type == 'iTXt') {
        final data = pngBytes.sublist(offset + 8, offset + 8 + length);
        if (_isLightplateItxtChunk(data)) {
          final kwLen = chunkKeyword.length;
          // keyword + 0x00 + compFlag + compMethod
          var idx = kwLen + 1;
          if (idx + 2 > data.length) return null;
          final compFlag = data[idx];
          idx += 2; // skip compFlag and compMethod
          // Skip language tag (null-terminated)
          while (idx < data.length && data[idx] != 0) {
            idx++;
          }
          if (idx >= data.length) return null;
          idx++; // skip null
          // Skip translated keyword (null-terminated)
          while (idx < data.length && data[idx] != 0) {
            idx++;
          }
          if (idx >= data.length) return null;
          idx++; // skip null
          final textBytes = data.sublist(idx);
          if (compFlag == 0) {
            return utf8.decode(textBytes);
          } else if (compFlag == 1) {
            return utf8.decode(zlib.decode(textBytes));
          }
          return null;
        }
      }
      offset = chunkEnd;
      if (type == 'IEND') break;
    }
    return null;
  }

  /// Generates a minimal valid 16x16 dark-gray PNG as a fallback when no preview image is available.
  static Uint8List buildFallbackPng({int width = 16, int height = 16}) {
    final ihdr = BytesBuilder(copy: false);
    _writeUint32BE(ihdr, width);
    _writeUint32BE(ihdr, height);
    ihdr.addByte(8); // bit depth
    ihdr.addByte(2); // color type: RGB
    ihdr.addByte(0); // compression
    ihdr.addByte(0); // filter
    ihdr.addByte(0); // interlace

    final raw = BytesBuilder(copy: false);
    for (var y = 0; y < height; y++) {
      raw.addByte(0); // filter type None
      for (var x = 0; x < width; x++) {
        raw.addByte(0x2A);
        raw.addByte(0x2A);
        raw.addByte(0x2A);
      }
    }
    final compressed = zlib.encode(raw.takeBytes());

    final out = BytesBuilder(copy: false);
    out.add(_pngSignature);
    out.add(_buildChunk('IHDR', ihdr.takeBytes()));
    out.add(_buildChunk('IDAT', compressed));
    out.add(_buildChunk('IEND', const <int>[]));
    return out.takeBytes();
  }
}
