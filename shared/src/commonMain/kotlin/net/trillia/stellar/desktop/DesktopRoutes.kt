package net.trillia.stellar.desktop

import kotlinx.serialization.Serializable
import uniffi.stellar_graph.EntityKind

@Serializable
object EmptyRoute : Route

@Serializable
object SchemaRoute : Route

@Serializable
object ImportRoute : Route

@Serializable
object SessionsRoute : Route

@Serializable
data class EntityTableRoute(
    val entityKind: EntityKind,
) : Route

interface Route
