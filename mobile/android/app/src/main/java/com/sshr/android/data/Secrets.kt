package com.sshr.android.data

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import android.util.Log
import java.security.GeneralSecurityException
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/** Private keys and passwords, encrypted with a key that never leaves the Android Keystore. */
class Secrets(private val store: KeyValue) {
    enum class Kind { PRIVATE_KEY, PASSWORD }

    fun save(hostId: String, kind: Kind, secret: String) {
        Log.i(TAG, "replace $kind of host $hostId")
        val cipher = Cipher.getInstance(TRANSFORMATION).apply { init(Cipher.ENCRYPT_MODE, key()) }
        val sealed = cipher.iv + cipher.doFinal(secret.toByteArray())
        store.set(name(hostId, kind), Base64.encodeToString(sealed, Base64.NO_WRAP))
    }

    fun has(hostId: String, kind: Kind): Boolean = store.get(name(hostId, kind)) != null

    /** `null` if there is none, or if the system has dropped the key that protects it. */
    fun load(hostId: String, kind: Kind): String? {
        val sealed = Base64.decode(store.get(name(hostId, kind)) ?: return null, Base64.NO_WRAP)
        return try {
            val spec = GCMParameterSpec(TAG_BITS, sealed, 0, IV_BYTES)
            val cipher = Cipher.getInstance(TRANSFORMATION).apply { init(Cipher.DECRYPT_MODE, key(), spec) }
            String(cipher.doFinal(sealed, IV_BYTES, sealed.size - IV_BYTES))
        } catch (e: GeneralSecurityException) {
            Log.e(TAG, "cannot decrypt $kind of host $hostId", e)
            null
        }
    }

    fun remove(hostId: String) = Kind.entries.forEach { store.set(name(hostId, it), null) }

    private fun name(hostId: String, kind: Kind) = "$hostId/$kind"

    private fun key(): SecretKey {
        val keys = KeyStore.getInstance(PROVIDER).apply { load(null) }
        (keys.getKey(ALIAS, null) as? SecretKey)?.let { return it }
        val spec = KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .build()
        return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, PROVIDER).apply { init(spec) }.generateKey()
    }

    private companion object {
        const val TAG = "sshr"
        const val PROVIDER = "AndroidKeyStore"
        const val ALIAS = "sshr-secrets"
        const val TRANSFORMATION = "AES/GCM/NoPadding"
        const val IV_BYTES = 12
        const val TAG_BITS = 128
    }
}
