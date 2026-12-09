package net.trillia.stellar.desktop

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.safeContentPadding
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import net.trillia.stellar.AppColors
import net.trillia.stellar.ConvertNotificationManager
import net.trillia.stellar.DevicesManager
import net.trillia.stellar.PlayerManager
import net.trillia.stellar.SchemaManager
import uniffi.stellar.Core

@Composable
fun DesktopApp(
    core: Core,
    devicesManager: DevicesManager,
    schemaManager: SchemaManager,
    playerManager: PlayerManager,
    convertNotificationManager: ConvertNotificationManager,
) {
    DesktopTheme {
        Column(
            modifier =
                Modifier
                    .background(AppColors.Background)
                    .safeContentPadding()
                    .fillMaxSize(),
        ) {
            Mainframe(core, devicesManager, schemaManager, playerManager = playerManager, convertNotificationManager)
        }
    }
}
