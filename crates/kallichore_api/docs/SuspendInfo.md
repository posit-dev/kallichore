# SuspendInfo

## Properties
Name | Type | Description | Notes
------------ | ------------- | ------------- | -------------
**reason** | [***models::SuspendReason**](suspendReason.md) |  | 
**suspended_at** | [**chrono::DateTime::<chrono::Utc>**](DateTime.md) |  | [optional] [default to None]
**last_used** | [**chrono::DateTime::<chrono::Utc>**](DateTime.md) |  | [optional] [default to None]
**disk_bytes** | **i64** |  | [optional] [default to None]
**memory_bytes_at_suspend** | **i64** |  | [optional] [default to None]
**object_count** | **i64** |  | [optional] [default to None]
**skipped** | [**Vec<models::SkippedObject>**](skippedObject.md) |  | [optional] [default to None]
**resume_attempts** | **i32** |  | [optional] [default to None]
**last_error** | **String** |  | [optional] [default to None]
**progress** | [***serde_json::Value**](.md) | The kernel's last suspend_progress message, while suspending | [optional] [default to None]
**state** | [***models::SuspendInfoState**](suspendInfo_state.md) |  | [optional] [default to None]

[[Back to Model list]](../README.md#documentation-for-models) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to README]](../README.md)


