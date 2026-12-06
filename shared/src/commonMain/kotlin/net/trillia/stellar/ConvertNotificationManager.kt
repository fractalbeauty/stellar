package net.trillia.stellar

import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import uniffi.stellar.ConvertNotification
import uniffi.stellar.ConvertNotificationHandler

class ConvertNotificationManager : ConvertNotificationHandler {
    private var _lastConvertNotificationState: MutableStateFlow<ConvertNotification?> = MutableStateFlow(null)

    val lastConvertNotificationState: StateFlow<ConvertNotification?>
        get() = _lastConvertNotificationState

    override fun onConvertNotification(notification: ConvertNotification) {
        _lastConvertNotificationState.value = notification
    }

    fun clearLastConvertNotification() {
        _lastConvertNotificationState.value = null
    }
}
