package io.github.gavinhamilton1.gosling

import android.app.KeyguardManager
import android.content.Context
import android.os.Build
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyInfo
import android.security.keystore.KeyProperties
import android.security.keystore.StrongBoxUnavailableException
import gosling.core.GoslingException
import gosling.core.PhoneKey
import java.io.File
import java.math.BigInteger
import java.security.KeyFactory
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.PrivateKey
import java.security.ProviderException
import java.security.SecureRandom
import java.security.Signature
import java.security.interfaces.ECPublicKey
import java.security.spec.ECGenParameterSpec

private const val STORE = "AndroidKeyStore"
private const val ALIAS = "identity"

/** This phone's identity. The private key is created in secure hardware and can't leave it. */
class PhoneIdentity(context: Context) : PhoneKey {
    private val key: PrivateKey
    private val point: ByteArray

    init {
        val store = KeyStore.getInstance(STORE).apply { load(null) }
        if (!store.containsAlias(ALIAS)) {
            try {
                try {
                    create(strongBox = true)
                } catch (_: StrongBoxUnavailableException) {
                    create(strongBox = false)
                }
            } catch (error: ProviderException) {
                // Without a screen lock, Android 14 can't make a key that needs the phone unlocked.
                if (context.getSystemService(KeyguardManager::class.java).isDeviceSecure) throw error
                throw GoslingException.Failed("Set a screen lock on this phone, then pair again.")
            }
        }
        key = store.getKey(ALIAS, null) as PrivateKey
        point = uncompressedPoint(store.getCertificate(ALIAS).publicKey as ECPublicKey)
        if (!isInHardware(key) && !isEmulatorBuild) {
            store.deleteEntry(ALIAS)
            throw GoslingException.Failed("This phone can't store keys in secure hardware.")
        }
    }

    override fun publicKey() = point

    override fun sign(message: ByteArray): ByteArray = try {
        Signature.getInstance("SHA256withECDSA").run {
            initSign(key)
            update(message)
            sign()
        }
    } catch (_: Exception) {
        throw GoslingException.Failed("This phone's key couldn't be used. Is it unlocked?")
    }

    private fun create(strongBox: Boolean) {
        val spec = KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_SIGN)
            .setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1"))
            .setDigests(KeyProperties.DIGEST_SHA256)
            .setUnlockedDeviceRequired(true)
            .setIsStrongBoxBacked(strongBox)
            .build()
        KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, STORE).run {
            initialize(spec)
            generateKeyPair()
        }
    }

    private fun isInHardware(key: PrivateKey): Boolean {
        val info = KeyFactory.getInstance(key.algorithm, STORE).getKeySpec(key, KeyInfo::class.java)
        return info.securityLevel == KeyProperties.SECURITY_LEVEL_STRONGBOX ||
            info.securityLevel == KeyProperties.SECURITY_LEVEL_TRUSTED_ENVIRONMENT
    }
}

private val isEmulatorBuild = BuildConfig.DEBUG && Build.HARDWARE == "ranchu"

/** SEC1: a 4, then X and Y as 32 bytes each. */
internal fun uncompressedPoint(key: ECPublicKey): ByteArray =
    byteArrayOf(4) + fixedWidth(key.w.affineX) + fixedWidth(key.w.affineY)

private fun fixedWidth(value: BigInteger): ByteArray {
    val bytes = value.toByteArray().dropWhile { it == 0.toByte() }.toByteArray()
    return ByteArray(32 - bytes.size) + bytes
}

/** Only gets this phone past the relay, so app-private storage is enough. Never backed up. */
fun relaySeed(context: Context): ByteArray {
    val file = File(context.noBackupFilesDir, "relay-seed")
    if (file.exists()) return file.readBytes()
    val seed = ByteArray(32).also(SecureRandom()::nextBytes)
    val temporary = File(context.noBackupFilesDir, "relay-seed.new")
    temporary.writeBytes(seed)
    check(temporary.renameTo(file)) { "The relay key couldn't be saved." }
    return seed
}
