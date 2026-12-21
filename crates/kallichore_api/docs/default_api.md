# default_api

All URIs are relative to *http://localhost*

Method | HTTP request | Description
------------- | ------------- | -------------
**client-heartbeat**](default_api.md#client-heartbeat) | **POST** /client_heartbeat | Notify the server that a client is connected
**get-server-configuration**](default_api.md#get-server-configuration) | **GET** /server_configuration | Get the server configuration
**get-suspend-store**](default_api.md#get-suspend-store) | **GET** /suspend_store | Get the state of the suspend store
**list-sessions**](default_api.md#list-sessions) | **GET** /sessions | List active sessions
**new-session**](default_api.md#new-session) | **PUT** /sessions | Create a new session
**register-mcp-workspace**](default_api.md#register-mcp-workspace) | **POST** /mcp/workspaces | Register a Positron workspace with the MCP server
**server-status**](default_api.md#server-status) | **GET** /status | Get server status and information
**set-server-configuration**](default_api.md#set-server-configuration) | **POST** /server_configuration | Change the server configuration
**shutdown-server**](default_api.md#shutdown-server) | **POST** /shutdown | Shut down all sessions and the server itself
**suspend-all**](default_api.md#suspend-all) | **POST** /suspend | Suspend several sessions
**adopt-session**](default_api.md#adopt-session) | **PUT** /sessions/{session_id}/adopt | Adopt an existing session
**cancel-suspend**](default_api.md#cancel-suspend) | **POST** /sessions/{session_id}/suspend/cancel | Cancel a suspend in progress
**channels-upgrade**](default_api.md#channels-upgrade) | **GET** /sessions/{session_id}/channels | Upgrade to a WebSocket or domain socket for channel communication
**connection-info**](default_api.md#connection-info) | **GET** /sessions/{session_id}/connection_info | Get Jupyter connection information for the session
**delete-session**](default_api.md#delete-session) | **DELETE** /sessions/{session_id} | Delete session
**deregister-mcp-workspace**](default_api.md#deregister-mcp-workspace) | **DELETE** /mcp/workspaces/{workspace_id} | Deregister a Positron workspace
**execute-code**](default_api.md#execute-code) | **POST** /sessions/{session_id}/execute | Execute code and return results
**get-session**](default_api.md#get-session) | **GET** /sessions/{session_id} | Get session details
**get-session-history**](default_api.md#get-session-history) | **GET** /sessions/{session_id}/history | Get the session's execution history
**get-suspended-variables**](default_api.md#get-suspended-variables) | **GET** /sessions/{session_id}/suspended_variables | Get the variables a suspended session saved
**interrupt-session**](default_api.md#interrupt-session) | **POST** /sessions/{session_id}/interrupt | Interrupt session
**kill-session**](default_api.md#kill-session) | **POST** /sessions/{session_id}/kill | Force quit session
**mcp-workspace-channel**](default_api.md#mcp-workspace-channel) | **GET** /mcp/workspaces/{workspace_id}/channel | Upgrade to a WebSocket carrying the MCP frontend channel
**reassign-session**](default_api.md#reassign-session) | **POST** /sessions/{session_id}/reassign | Give a suspended session to another workspace
**restart-session**](default_api.md#restart-session) | **POST** /sessions/{session_id}/restart | Restart a session
**restore-session**](default_api.md#restore-session) | **POST** /sessions/{session_id}/restore | Control the restore of a resumed session
**resume-session**](default_api.md#resume-session) | **POST** /sessions/{session_id}/resume | Resume a suspended session
**start-session**](default_api.md#start-session) | **POST** /sessions/{session_id}/start | Start a session
**suspend-session**](default_api.md#suspend-session) | **POST** /sessions/{session_id}/suspend | Suspend a session
**update-client-metadata**](default_api.md#update-client-metadata) | **PUT** /sessions/{session_id}/client_metadata | Replace a session's client metadata


# **client-heartbeat**
> serde_json::Value client-heartbeat(client_heartbeat)
Notify the server that a client is connected

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
  **client_heartbeat** | [**ClientHeartbeat**](ClientHeartbeat.md)|  | 

### Return type

[**serde_json::Value**](AnyType.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: application/json
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **get-server-configuration**
> models::ServerConfiguration get-server-configuration()
Get the server configuration

### Required Parameters
This endpoint does not need any parameter.

### Return type

[**models::ServerConfiguration**](serverConfiguration.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: Not defined
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **get-suspend-store**
> models::SuspendStore get-suspend-store()
Get the state of the suspend store

### Required Parameters
This endpoint does not need any parameter.

### Return type

[**models::SuspendStore**](suspendStore.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: Not defined
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **list-sessions**
> models::SessionList list-sessions()
List active sessions

### Required Parameters
This endpoint does not need any parameter.

### Return type

[**models::SessionList**](sessionList.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: Not defined
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **new-session**
> models::NewSession200Response new-session(new_session)
Create a new session

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
  **new_session** | [**NewSession**](NewSession.md)|  | 

### Return type

[**models::NewSession200Response**](new_session_200_response.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: application/json
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **register-mcp-workspace**
> models::McpWorkspace register-mcp-workspace(mcp_workspace_registration)
Register a Positron workspace with the MCP server

Registers (or re-registers) a workspace and starts the MCP listener if it isn't already running. Re-registering with a known workspace ID returns the same bearer token, so agents launched from terminals that outlived the window keep working. The server keeps no state across restarts, so a caller that wants the token to outlive the server supplies the one it was issued before.

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
  **mcp_workspace_registration** | [**McpWorkspaceRegistration**](McpWorkspaceRegistration.md)|  | 

### Return type

[**models::McpWorkspace**](mcpWorkspace.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: application/json
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **server-status**
> models::ServerStatus server-status()
Get server status and information

### Required Parameters
This endpoint does not need any parameter.

### Return type

[**models::ServerStatus**](serverStatus.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: Not defined
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **set-server-configuration**
> serde_json::Value set-server-configuration(server_configuration)
Change the server configuration

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
  **server_configuration** | [**ServerConfiguration**](ServerConfiguration.md)|  | 

### Return type

[**serde_json::Value**](AnyType.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: application/json
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **shutdown-server**
> serde_json::Value shutdown-server(optional)
Shut down all sessions and the server itself

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
 **optional** | **map[string]interface{}** | optional parameters | nil if no parameters

### Optional Parameters
Optional parameters are passed through a map[string]interface{}.

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
 **shutdown_server** | [**ShutdownServer**](ShutdownServer.md)|  | 

### Return type

[**serde_json::Value**](AnyType.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: application/json
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **suspend-all**
> models::SuspendAllResult suspend-all(suspend_all)
Suspend several sessions

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
  **suspend_all** | [**SuspendAll**](SuspendAll.md)|  | 

### Return type

[**models::SuspendAllResult**](suspendAllResult.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: application/json
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **adopt-session**
> serde_json::Value adopt-session(session_id, connection_info)
Adopt an existing session

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
  **session_id** | **String**|  | 
  **connection_info** | [**ConnectionInfo**](ConnectionInfo.md)|  | 

### Return type

[**serde_json::Value**](AnyType.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: application/json
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **cancel-suspend**
> serde_json::Value cancel-suspend(session_id)
Cancel a suspend in progress

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
  **session_id** | **String**|  | 

### Return type

[**serde_json::Value**](AnyType.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: Not defined
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **channels-upgrade**
> String channels-upgrade(session_id)
Upgrade to a WebSocket or domain socket for channel communication

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
  **session_id** | **String**|  | 

### Return type

[**String**](string.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: Not defined
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **connection-info**
> models::ConnectionInfo connection-info(session_id)
Get Jupyter connection information for the session

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
  **session_id** | **String**|  | 

### Return type

[**models::ConnectionInfo**](connectionInfo.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: Not defined
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **delete-session**
> serde_json::Value delete-session(session_id)
Delete session

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
  **session_id** | **String**|  | 

### Return type

[**serde_json::Value**](AnyType.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: Not defined
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **deregister-mcp-workspace**
> deregister-mcp-workspace(workspace_id)
Deregister a Positron workspace

Removes the workspace and invalidates its token. When the last workspace is removed the MCP listener stops and its port is released.

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
  **workspace_id** | **String**|  | 

### Return type

 (empty response body)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: Not defined
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **execute-code**
> models::ExecuteReply execute-code(session_id, execute_request)
Execute code and return results

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
  **session_id** | **String**|  | 
  **execute_request** | [**ExecuteRequest**](ExecuteRequest.md)|  | 

### Return type

[**models::ExecuteReply**](executeReply.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: application/json
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **get-session**
> models::ActiveSession get-session(session_id)
Get session details

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
  **session_id** | **String**|  | 

### Return type

[**models::ActiveSession**](activeSession.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: Not defined
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **get-session-history**
> Vec<models::ExecutionHistoryEntry> get-session-history(session_id)
Get the session's execution history

Returns the executions the session has run, oldest first. Only the most recent 100 are kept.

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
  **session_id** | **String**|  | 

### Return type

[**Vec<models::ExecutionHistoryEntry>**](executionHistoryEntry.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: Not defined
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **get-suspended-variables**
> serde_json::Value get-suspended-variables(session_id)
Get the variables a suspended session saved

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
  **session_id** | **String**|  | 

### Return type

[**serde_json::Value**](AnyType.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: Not defined
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **interrupt-session**
> serde_json::Value interrupt-session(session_id)
Interrupt session

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
  **session_id** | **String**|  | 

### Return type

[**serde_json::Value**](AnyType.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: Not defined
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **kill-session**
> serde_json::Value kill-session(session_id)
Force quit session

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
  **session_id** | **String**|  | 

### Return type

[**serde_json::Value**](AnyType.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: Not defined
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **mcp-workspace-channel**
> mcp-workspace-channel(workspace_id)
Upgrade to a WebSocket carrying the MCP frontend channel

Opens the bidirectional channel over which a window pushes its workspace's command catalog and foreground session, and over which the supervisor brokers agent command requests.

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
  **workspace_id** | **String**|  | 

### Return type

 (empty response body)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: Not defined
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **reassign-session**
> models::ActiveSession reassign-session(session_id, reassign_session)
Give a suspended session to another workspace

Rewrites the stored record's workspace and client metadata, and sets its instance_id to this server's. Only for suspended sessions that no live supervisor holds.

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
  **session_id** | **String**|  | 
  **reassign_session** | [**ReassignSession**](ReassignSession.md)|  | 

### Return type

[**models::ActiveSession**](activeSession.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: application/json
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **restart-session**
> serde_json::Value restart-session(session_id, optional)
Restart a session

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
  **session_id** | **String**|  | 
 **optional** | **map[string]interface{}** | optional parameters | nil if no parameters

### Optional Parameters
Optional parameters are passed through a map[string]interface{}.

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
 **session_id** | **String**|  | 
 **restart_session** | [**RestartSession**](RestartSession.md)|  | 

### Return type

[**serde_json::Value**](AnyType.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: application/json
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **restore-session**
> serde_json::Value restore-session(session_id, restore_action)
Control the restore of a resumed session

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
  **session_id** | **String**|  | 
  **restore_action** | [**RestoreAction**](RestoreAction.md)|  | 

### Return type

[**serde_json::Value**](AnyType.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: application/json
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **resume-session**
> models::ResumeResult resume-session(session_id, optional)
Resume a suspended session

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
  **session_id** | **String**|  | 
 **optional** | **map[string]interface{}** | optional parameters | nil if no parameters

### Optional Parameters
Optional parameters are passed through a map[string]interface{}.

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
 **session_id** | **String**|  | 
 **resume_session** | [**ResumeSession**](ResumeSession.md)|  | 

### Return type

[**models::ResumeResult**](resumeResult.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: application/json
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **start-session**
> serde_json::Value start-session(session_id)
Start a session

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
  **session_id** | **String**|  | 

### Return type

[**serde_json::Value**](AnyType.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: Not defined
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **suspend-session**
> models::SuspendCheck suspend-session(session_id, suspend_session)
Suspend a session

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
  **session_id** | **String**|  | 
  **suspend_session** | [**SuspendSession**](SuspendSession.md)|  | 

### Return type

[**models::SuspendCheck**](suspendCheck.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: application/json
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

# **update-client-metadata**
> models::ActiveSession update-client-metadata(session_id, update_client_metadata)
Replace a session's client metadata

Replaces the client metadata of a running session and of its stored suspend record, if it has one. Clients use it to keep the metadata current, as when a notebook is renamed.

### Required Parameters

Name | Type | Description  | Notes
------------- | ------------- | ------------- | -------------
  **session_id** | **String**|  | 
  **update_client_metadata** | [**UpdateClientMetadata**](UpdateClientMetadata.md)|  | 

### Return type

[**models::ActiveSession**](activeSession.md)

### Authorization

No authorization required

### HTTP request headers

 - **Content-Type**: application/json
 - **Accept**: application/json

[[Back to top]](#) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to Model list]](../README.md#documentation-for-models) [[Back to README]](../README.md)

