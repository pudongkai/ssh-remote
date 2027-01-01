package com.sshr.android.data

import org.json.JSONObject

enum class AuthKind { KEY, PASSWORD }

/** A Mac to connect to. The private key and the password are kept in `Secrets`. */
data class Host(
    val id: String,
    val name: String,
    val address: String,
    val port: Int,
    val user: String,
    val auth: AuthKind,
    /** One line for `~/.ssh/authorized_keys`; present once a key was created. */
    val publicKey: String?,
    /** Fingerprint of the host key the user confirmed. */
    val fingerprint: String?,
) {
    val title: String get() = name.ifEmpty { address }

    fun toJson(): JSONObject = JSONObject()
        .put("id", id)
        .put("name", name)
        .put("address", address)
        .put("port", port)
        .put("user", user)
        .put("auth", auth.name)
        .putOpt("publicKey", publicKey)
        .putOpt("fingerprint", fingerprint)

    companion object {
        const val DEFAULT_PORT = 22

        fun fromJson(json: JSONObject): Host = Host(
            id = json.getString("id"),
            name = json.getString("name"),
            address = json.getString("address"),
            port = json.getInt("port"),
            user = json.getString("user"),
            auth = AuthKind.valueOf(json.getString("auth")),
            publicKey = json.optString("publicKey").ifEmpty { null },
            fingerprint = json.optString("fingerprint").ifEmpty { null },
        )
    }
}
