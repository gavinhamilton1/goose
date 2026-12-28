package io.github.gavinhamilton1.gosling

import java.math.BigInteger
import java.security.KeyPairGenerator
import java.security.interfaces.ECPublicKey
import java.security.spec.ECGenParameterSpec
import kotlin.test.Test
import kotlin.test.assertEquals

class PhoneTest {
    /** Some coordinates are shorter than 32 bytes, or gain a sign byte. */
    @Test
    fun `public keys always have the same length`() {
        val generator = KeyPairGenerator.getInstance("EC")
        generator.initialize(ECGenParameterSpec("secp256r1"))
        repeat(2000) {
            val key = generator.generateKeyPair().public as ECPublicKey
            val point = uncompressedPoint(key)
            assertEquals(65, point.size)
            assertEquals(4, point[0])
            assertEquals(key.w.affineX, BigInteger(1, point.copyOfRange(1, 33)))
            assertEquals(key.w.affineY, BigInteger(1, point.copyOfRange(33, 65)))
        }
    }

    @Test
    fun `only finished markers are hidden`() {
        assertEquals("a b c", formatted("a **b** `c`").text)
        assertEquals("a **b", formatted("a **b").text)
    }
}
