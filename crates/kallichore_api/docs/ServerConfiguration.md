# ServerConfiguration

## Properties
Name | Type | Description | Notes
------------ | ------------- | ------------- | -------------
**idle_shutdown_hours** | **i32** | The number of hours the server will wait before shutting down idle sessions (-1 if idle shutdown is disabled) | [optional] [default to None]
**resource_sample_interval_ms** | **i32** | The interval in milliseconds at which resource usage is sampled. A value of 0 disables resource usage sampling. | [optional] [default to None]
**resource_include_children** | **bool** | Whether the resource usage reported for a session includes the usage of its child processes. When false, only the session's own process is measured. | [optional] [default to None]
**log_level** | [***models::ServerConfigurationLogLevel**](serverConfiguration_log_level.md) |  | [optional] [default to None]
**shutdown_action** | [***models::ShutdownAction**](shutdownAction.md) |  | [optional] [default to None]
**suspend_max_bytes** | **i64** | The most bytes the suspend store may hold; 0 means no limit | [optional] [default to None]
**suspend_dir** | **String** | The directory that holds suspended sessions. Changing it is refused while a session is being suspended or resumed | [optional] [default to None]
**suspend_expire_days** | **i32** | Days after which suspended sessions are deleted; 0 means never | [optional] [default to None]
**suspend_unserializable** | [***models::UnserializableAction**](unserializableAction.md) |  | [optional] [default to None]
**no_client_grace_seconds** | **i32** | With suspend enabled (--suspend-dir): how long the server waits, once no client process is alive and no session is connected, before shutting down as if idle (with its shutdown_action). While idle_suspend_seconds is set, the server also waits until no session is running. 0 means never | [optional] [default to None]
**idle_suspend_seconds** | **i32** | With suspend enabled (--suspend-dir): how long a session must be both idle and disconnected before it is suspended. The server keeps running. 0 means never | [optional] [default to None]
**idle_suspend_blocked** | [***models::BlockedAction**](blockedAction.md) |  | [optional] [default to None]

[[Back to Model list]](../README.md#documentation-for-models) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to README]](../README.md)


