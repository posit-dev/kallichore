# SuspendAll

## Properties
Name | Type | Description | Notes
------------ | ------------- | ------------- | -------------
**session_ids** | **Vec<String>** | The sessions to suspend; all running sessions if omitted | [optional] [default to None]
**mode** | [***models::SuspendAllMode**](suspendAll_mode.md) |  | 
**reason** | [***models::SuspendReason**](suspendReason.md) |  | 
**shutdown** | **bool** | Exit the server afterwards. In best_effort mode, sessions that could not be suspended are shut down and the server exits; in strict mode the server exits only if every session was suspended. A client attaching to a session being suspended for idle, shutdown or host cancels the operation and the exit | [optional] [default to None]

[[Back to Model list]](../README.md#documentation-for-models) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to README]](../README.md)


