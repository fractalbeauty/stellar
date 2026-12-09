package net.trillia.stellar

import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import uniffi.stellar.SchemaChangeHandler
import uniffi.stellar_player.PlayerEventHandler
import uniffi.stellar_player.PlayerState
import uniffi.stellar_sync.Schema

class PlayerManager : PlayerEventHandler {
    private var _playerState: MutableStateFlow<PlayerState?> = MutableStateFlow(null)

    val playerState: StateFlow<PlayerState?>
        get() = _playerState

    override fun onStateChange(state: PlayerState) {
        _playerState.value = state
    }
}
