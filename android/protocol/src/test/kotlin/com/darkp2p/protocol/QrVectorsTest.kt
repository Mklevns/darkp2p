package com.darkp2p.protocol

import com.google.zxing.common.BitMatrix
import com.google.zxing.qrcode.decoder.Decoder
import kotlin.test.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertTrue

/**
 * The web page draws its share link as a QR code with its own encoder. ZXing,
 * which the app uses to scan, must read every code in the page's vectors back
 * to the exact bytes, at level M and without correcting a single error.
 */
class QrVectorsTest {
    @Test
    fun `ZXing reads every QR code the page draws`() {
        val vectors = Vectors.list("qr")
        assertTrue(vectors.size >= 10)
        val versions = HashSet<Int>()
        for (v in vectors) {
            val name = v.str("name")
            val rows = v.arr("rows").map { (it as JsonValue.Str).value }
            val size = rows.size
            assertEquals(v.int("version") * 4 + 17, size, name)
            val matrix = BitMatrix(size)
            for ((y, row) in rows.withIndex()) {
                assertEquals(size, row.length, name)
                for (x in 0 until size) if (row[x] == '1') matrix.set(x, y)
            }
            val result = Decoder().decode(matrix)
            assertEquals("M", result.ecLevel, name)
            assertEquals(0, result.errorsCorrected, name)
            val bytes = result.byteSegments.orEmpty().fold(ByteArray(0)) { acc, seg -> acc + seg }
            assertContentEquals(v.str("text").toByteArray(Charsets.UTF_8), bytes, name)
            versions += v.int("version")
        }
        // Version 1, version 7 and up (version bits), and 10 and up (16-bit length) are all covered.
        assertTrue(1 in versions && versions.any { it in 7..9 } && versions.any { it >= 10 }, versions.toString())
    }
}
