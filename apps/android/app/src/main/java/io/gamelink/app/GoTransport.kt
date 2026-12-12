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
        link.address?.let {
            val index = java.net.NetworkInterface.getByInetAddress(it.address).index
            config.put("lanIPv4", it.address.hostAddress).put("lanPrefix", it.prefixLength)
                .put("interfaceIndex", index)
        }
        return config
    }
    fun start(invitation: String, address: String, prefix: Int, interfaceIndex: Int, key: ByteArray): mobile.Runtime =
        Mobile.start(JSONObject().put("invitation", invitation).put("lanIPv4", address)
            .put("lanPrefix", prefix).put("interfaceIndex", interfaceIndex)
            .put("allowLocalRelay", false).toString(), key)
}
