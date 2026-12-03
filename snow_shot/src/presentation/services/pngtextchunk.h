// SPDX-License-Identifier: GPL-3.0-or-later
#ifndef SNOW_SHOT_PRESENTATION_PNGTEXTCHUNK_H
#define SNOW_SHOT_PRESENTATION_PNGTEXTCHUNK_H

#include <cstddef>
#include <cstdint>
#include <string>
#include <string_view>

namespace snow_shot::presentation {

// Size of the signature and the IHDR chunk. Text goes right behind them, where readers find it
// without decoding the image.
inline constexpr std::size_t kPngTextOffset = 33;

// An uncompressed iTXt chunk. The keyword is Latin-1, the text UTF-8.
inline std::string pngTextChunk(std::string_view keyword, std::string_view text) {
    std::string body = "iTXt";
    body.append(keyword);
    // Keyword terminator, compression flag and method, empty language and translated keyword.
    body.append(5, '\0');
    body.append(text);

    std::uint32_t crc = 0xFFFFFFFFU;
    for (const char value : body) {
        crc ^= static_cast<unsigned char>(value);
        for (int bit = 0; bit < 8; ++bit)
            crc = (crc >> 1U) ^ ((crc & 1U) != 0U ? 0xEDB88320U : 0U);
    }
    crc ^= 0xFFFFFFFFU;

    const auto bigEndian = [](std::uint32_t value) {
        std::string bytes;
        for (int shift = 24; shift >= 0; shift -= 8)
            bytes.push_back(static_cast<char>((value >> static_cast<unsigned>(shift)) & 0xFFU));
        return bytes;
    };
    return bigEndian(static_cast<std::uint32_t>(body.size() - 4)) + body + bigEndian(crc);
}

inline bool canHoldPngText(std::string_view png) {
    return png.size() > kPngTextOffset &&
           png.substr(0, 8) == std::string_view("\x89PNG\r\n\x1a\n", 8) &&
           png.substr(12, 4) == "IHDR";
}

} // namespace snow_shot::presentation

#endif // SNOW_SHOT_PRESENTATION_PNGTEXTCHUNK_H
