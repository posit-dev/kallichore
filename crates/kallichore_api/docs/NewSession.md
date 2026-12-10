# NewSession

## Properties
Name | Type | Description | Notes
------------ | ------------- | ------------- | -------------
**session_id** | **String** | A unique identifier for the session | 
**display_name** | **String** | A human-readable name for the session | 
**language** | **String** | The interpreter language | 
**username** | **String** | The username of the user who owns the session | 
**input_prompt** | **String** | The text to use to prompt for input | 
**continuation_prompt** | **String** | The text to use to prompt for input continuations | 
**argv** | **Vec<String>** | The program and command-line parameters for the session | 
**session_mode** | [***models::SessionMode**](sessionMode.md) |  | 
**working_directory** | **String** | The working directory in which to start the session. | 
**notebook_uri** | **String** | For notebook sessions, the URI of the notebook file | [optional] [default to None]
**env** | [**Vec<models::VarAction>**](varAction.md) | A list of environment variable actions to perform | 
**connection_timeout** | **i32** | The number of seconds to wait for a connection to the session's ZeroMQ sockets before timing out | [optional] [default to Some(30)]
**interrupt_mode** | [***models::InterruptMode**](interrupt_mode.md) |  | 
**protocol_version** | **String** | The Jupyter protocol version supported by the underlying kernel | [optional] [default to Some("5.3".to_string())]
**startup_environment** | [***models::StartupEnvironment**](startupEnvironment.md) |  | 
**startup_environment_arg** | **String** | The command or script to run before starting the session | [optional] [default to None]
**workspace_id** | **String** | The MCP workspace creating the session, if the client has registered one. The session belongs to that workspace: agents reach it through that workspace's MCP endpoint and no other. | [optional] [default to None]
**client_metadata** | [***serde_json::Value**](.md) | Opaque data the client needs to rebuild the session after a suspend. Stored and returned verbatim. | [optional] [default to None]
**workspace_key** | **String** | The client's key for the workspace the session belongs to, recorded with the session when it is suspended. Not the MCP workspace ID. | [optional] [default to None]

[[Back to Model list]](../README.md#documentation-for-models) [[Back to API list]](../README.md#documentation-for-api-endpoints) [[Back to README]](../README.md)


