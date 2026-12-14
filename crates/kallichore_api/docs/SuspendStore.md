# SuspendStore

## Properties
Name | Type | Description | Notes
------------ | ------------- | ------------- | -------------
**path** | **String** |  | 
**used_bytes** | **i64** |  | 
**max_bytes** | **i64** | The most bytes the store may hold; 0 means no limit | 
**free_disk_bytes** | **i64** | The bytes the store can still write: the lesser of the free space on its disk and what is left of the user's disk quota. Absent when it cannot be determined | [optional] [default to None]
**free_disk_source** | **String** | The device or file system that holds the store | [optional] [default to None]
**free_disk_quota** | **bool** | Whether free_disk_bytes is what is left of the user's disk quota, rather than the free space on the disk | [optional] [default to None]
**session_count** | **i32** |  | 

[[Back to Model list]](../README.md#documentation-for-models) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to README]](../README.md)


