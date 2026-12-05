package com.darkp2p.app

import com.google.zxing.BarcodeFormat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.EncodeHintType
import com.google.zxing.LuminanceSource
import com.google.zxing.ReaderException
import com.google.zxing.common.BitMatrix
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.multi.qrcode.QRCodeMultiReader
import com.google.zxing.qrcode.QRCodeReader
import com.google.zxing.qrcode.QRCodeWriter

/** QR codes, made and read on the device. Nothing is sent anywhere to do it. */
object QrCodes {
    /** The code for [text], one cell per module plus a quiet border. */
    fun encode(text: String): BitMatrix =
        QRCodeWriter().encode(text, BarcodeFormat.QR_CODE, 0, 0, mapOf(EncodeHintType.MARGIN to 2, EncodeHintType.CHARACTER_SET to "UTF-8"))

    /**
     * The text of a QR code in [source], or null if there is none to read.
     *
     * The single-code reader takes the first three finder-like shapes it ranks
     * best; in about 1 code in 150 a run of data modules looks like a finder
     * pattern and it picks the wrong three. The multi-code reader tries the
     * other combinations, so it is asked when the first read fails.
     */
    fun decode(source: LuminanceSource): String? {
        val hints = mapOf(DecodeHintType.TRY_HARDER to true)
        return try {
            QRCodeReader().decode(BinaryBitmap(HybridBinarizer(source)), hints).text
        } catch (e: ReaderException) {
            try {
                QRCodeMultiReader().decodeMultiple(BinaryBitmap(HybridBinarizer(source)), hints).firstOrNull()?.text
            } catch (e: ReaderException) {
                null
            }
        }
    }
}
