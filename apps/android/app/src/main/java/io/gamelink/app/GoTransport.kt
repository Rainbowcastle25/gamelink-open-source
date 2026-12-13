package io.gamelink.app

import mobile.Mobile
import org.json.JSONObject

/** Narrow boundary. Go owns all sockets and gameplay bytes. Kotlin only calls
 * identity, validation, start/stop and safe status operations. */
object GoTransport {
    fun identity(): ByteArray = Mobile.generateIdentity()
    fun publicKey(key: ByteArray): String = Mobile.publicKey(key)
    fun preview(invitation: String): JSONObject = JSONObject(Mobile.previewInvitation(invitation))
    fun phoneConfig(invitation: String, link: PhoneLink): JSONObject {
        val config = JSONObject().put("invitation", invitation).put("phone", true)
        // The native runtime can still validate loopback candidates without
        // an interface snapshot. Never send it an incomplete address tuple.
        val address = link.address ?: return config
        val index = try {
            java.net.NetworkInterface.getByInetAddress(address)?.index
        } catch (_: java.net.SocketException) {
            null
        } catch (_: SecurityException) {
            null
        }
        if (index != null && index > 0) {
            config.put("lanIPv4", address.hostAddress).put("lanPrefix", link.prefix).put("interfaceIndex", index)
        }
        return config
    }
    fun start(invitation: String, address: String, prefix: Int, interfaceIndex: Int, key: ByteArray): mobile.Runtime =
        Mobile.start(JSONObject().put("invitation", invitation).put("lanIPv4", address)
            .put("lanPrefix", prefix).put("interfaceIndex", interfaceIndex)
            .put("allowLocalRelay", false).toString(), key)
}
