# RestoreProgress

## Properties
Name | Type | Description | Notes
------------ | ------------- | ------------- | -------------
**state** | [***models::RestoreProgressState**](restoreProgress_state.md) |  | 
**pause_reason** | [***models::RestoreProgressPauseReason**](restoreProgress_pause_reason.md) |  | [optional] [default to None]
**total_bytes** | **i64** |  | 
**loaded_bytes** | **i64** |  | 
**total_objects** | **i64** |  | 
**loaded_objects** | **i64** |  | 
**failed_objects** | **i64** |  | 
**current** | [***serde_json::Value**](.md) | The object being loaded: name and bytes | [optional] [default to None]

[[Back to Model list]](../README.md#documentation-for-models) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to README]](../README.md)


