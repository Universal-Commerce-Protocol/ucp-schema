//! UCP Schema CLI
//!
//! Command-line interface for resolving and validating UCP schemas.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use ucp_schema::{
    bundle_refs, bundle_refs_with_url_mapping, compose_from_payload, compose_schema,
    detect_direction, extract_capabilities, extract_capabilities_from_profile,
    extract_jsonrpc_payload, generate_openapi, generate_types, lint, load_schema, load_schema_auto,
    load_schema_str, resolve, select_operation_schema, validate, CodegenError, ComposeError,
    DetectedDirection, Direction, FileStatus, GenerateOpenApiOptions, GenerateTypesOptions,
    ResolveError, ResolveOptions, SchemaBaseConfig, ValidateError,
};

#[cfg(feature = "remote")]
use ucp_schema::{bundle_refs_remote, is_url};

/// Errors with associated CLI exit codes.
trait CliExitCode {
    fn exit_code(&self) -> u8;
}

impl CliExitCode for ResolveError {
    fn exit_code(&self) -> u8 {
        ResolveError::exit_code(self) as u8
    }
}

impl CliExitCode for ComposeError {
    fn exit_code(&self) -> u8 {
        ComposeError::exit_code(self) as u8
    }
}

impl CliExitCode for CodegenError {
    fn exit_code(&self) -> u8 {
        CodegenError::exit_code(self) as u8
    }
}

/// Map an error to a CLI exit code, reporting it in the configured format.
fn cli_err<E: std::fmt::Display + CliExitCode>(json_output: bool) -> impl FnOnce(E) -> u8 {
    move |e| {
        report_error(json_output, &e.to_string());
        e.exit_code()
    }
}

/// Like cli_err but with a message prefix for additional context.
fn cli_err_ctx<'a, E: std::fmt::Display + CliExitCode>(
    json_output: bool,
    context: &'a str,
) -> impl FnOnce(E) -> u8 + 'a {
    move |e| {
        report_error(json_output, &format!("{}: {}", context, e));
        e.exit_code()
    }
}

/// Determine direction from CLI flags and optional inference.
///
/// Priority: explicit --request/--response flags override inference.
/// When neither flag is set, uses inferred direction if available.
fn determine_direction(
    request_flag: bool,
    response_flag: bool,
    inferred: Option<Direction>,
) -> Option<Direction> {
    if request_flag {
        Some(Direction::Request)
    } else if response_flag {
        Some(Direction::Response)
    } else {
        inferred
    }
}

#[derive(Parser)]
#[command(name = "ucp-schema")]
#[command(about = "Resolve and validate UCP schema annotations")]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Compile exact MCP tools from canonical OpenRPC services.
    GenerateMcp(McpArgs),

    /// Link a local, already-resolved Draft 2020-12 schema without fetching or factoring.
    Export(ExportArgs),

    /// Resolve a schema for a specific direction and operation.
    /// Accepts a schema file or a self-describing payload (auto-composes if payload detected).
    Resolve(ResolveArgs),

    /// Validate a payload against a resolved schema
    Validate(ValidateArgs),

    /// Compose capability schemas from a self-describing payload (annotations preserved)
    Compose(ComposeArgs),

    /// Lint schema files for errors (syntax, broken refs, invalid annotations)
    Lint(LintArgs),

    /// Generate a self-contained JSON Schema 2020-12 type bundle ($defs) from a UCP profile or capability set
    #[command(name = "generate-types")]
    GenerateTypes(GenerateTypesArgs),

    /// Generate an OpenAPI 3.1.0 specification from a UCP discovery profile or vertical schema directory
    #[command(
        name = "generate-openapi",
        group(clap::ArgGroup::new("src").required(true).args(["profile", "schema_dir"]))
    )]
    GenerateOpenapi(GenerateOpenapiArgs),
}

#[derive(Args)]
struct McpArgs {
    #[arg(
        long,
        required_unless_present = "schema_dir",
        conflicts_with = "schema_dir"
    )]
    profile: Option<String>,
    #[arg(long, required_unless_present = "profile", requires = "vertical")]
    schema_dir: Option<PathBuf>,
    #[arg(long, requires = "schema_dir")]
    vertical: Option<String>,
    #[arg(long, requires = "schema_dir")]
    capability: Vec<String>,
    #[arg(long, requires = "schema_dir")]
    extension: Vec<String>,
    #[arg(long)]
    schema_local_base: Option<PathBuf>,
    #[arg(long, requires = "schema_local_base")]
    schema_remote_base: Option<String>,
    #[arg(long)]
    omit_meta: bool,
    #[arg(long)]
    include_output_schemas: bool,
    #[arg(long)]
    no_compact: bool,
    /// Advertise a sound tool-core projection and pair exact schemas in compilationReport
    #[arg(long, value_parser = ["ucp-tool-core"])]
    tool_profile: Option<String>,
    #[arg(long, short)]
    output: Option<PathBuf>,
}

#[derive(Args)]
struct ExportArgs {
    schema: PathBuf,
    /// Register this schema region explicitly (e.g. inside an OpenRPC document).
    #[arg(long, default_value = "")]
    schema_pointer: String,
    /// Select a schema coordinate within the registered region (defaults to its root).
    #[arg(long)]
    pointer: Option<String>,
    /// Absolute logical retrieval URI (defaults to the canonical input file URI).
    #[arg(long)]
    base_uri: Option<String>,
    #[arg(long, short)]
    output: Option<PathBuf>,
    #[arg(long)]
    pretty: bool,
}

#[derive(Args)]
struct ResolveArgs {
    /// Schema or payload source: file path or URL (http:// or https://)
    schema: String,

    /// Resolve for request direction (auto-inferred for payloads)
    #[arg(long, conflicts_with = "response")]
    request: bool,

    /// Resolve for response direction (auto-inferred for payloads)
    #[arg(long, conflicts_with = "request")]
    response: bool,

    /// Operation to resolve for (e.g., create, update, read)
    #[arg(long, short)]
    op: String,

    /// Select an explicit $defs entry to output (e.g. search_response,
    /// business_schema, error_response), overriding the {op}_{direction}
    /// derivation for container-shaped schemas.
    #[arg(long)]
    def: Option<String>,

    /// Output file (stdout if not specified)
    #[arg(long)]
    output: Option<PathBuf>,

    /// Pretty-print JSON output
    #[arg(long)]
    pretty: bool,

    /// Materialize external $refs into a self-contained schema; recursive
    /// references are retained with their resource identity (schema input only)
    #[arg(long)]
    bundle: bool,

    /// Local directory containing schema files (used when input is a payload)
    #[arg(long)]
    schema_local_base: Option<PathBuf>,

    /// URL prefix to strip when mapping to local (e.g., https://ucp.dev/draft)
    #[arg(long, requires = "schema_local_base")]
    schema_remote_base: Option<String>,

    /// Strict mode: set additionalProperties=false to reject unknown fields (default: false)
    #[arg(long, default_value_t = false, action = clap::ArgAction::Set)]
    strict: bool,

    /// Include future fields: omit-visibility fields with a transition targeting
    /// non-omit (planned additions). Surfaces them with x-ucp-schema-transition
    /// metadata but does not add to required.
    #[arg(long)]
    include_future: bool,

    /// Print pipeline stages to stderr for debugging
    #[arg(long, short)]
    verbose: bool,
}

#[derive(Args)]
struct ValidateArgs {
    /// Payload file to validate, or '-' to read from stdin
    payload: PathBuf,

    /// Explicit schema (default: infer from payload's UCP metadata)
    #[arg(long)]
    schema: Option<String>,

    /// Local directory containing schema files
    #[arg(long)]
    schema_local_base: Option<PathBuf>,

    /// URL prefix to strip when mapping to local (e.g., https://ucp.dev/draft)
    #[arg(long, requires = "schema_local_base")]
    schema_remote_base: Option<String>,

    /// Agent profile URL (REST pattern: profile via header, payload is raw object)
    #[arg(long, conflicts_with = "schema")]
    profile: Option<String>,

    /// Validate as request (auto-inferred if omitted)
    #[arg(long, conflicts_with = "response")]
    request: bool,

    /// Validate as response (auto-inferred if omitted)
    #[arg(long, conflicts_with = "request")]
    response: bool,

    /// Operation to validate for (e.g., create, update, read)
    #[arg(long, short)]
    op: String,

    /// Validate against an explicit $defs entry (e.g. search_response,
    /// business_schema, error_response), overriding the {op}_{direction}
    /// derivation. Works on any schema that defines the named $def.
    #[arg(long)]
    def: Option<String>,

    /// Output results as JSON (for automation)
    #[arg(long)]
    json: bool,

    /// Strict mode: reject unknown fields (default: false)
    #[arg(long, default_value_t = false, action = clap::ArgAction::Set)]
    strict: bool,

    /// Print pipeline stages to stderr for debugging
    #[arg(long, short)]
    verbose: bool,
}

#[derive(Args)]
struct ComposeArgs {
    /// Payload file with UCP capabilities metadata
    payload: PathBuf,

    /// Local directory containing schema files
    #[arg(long)]
    schema_local_base: Option<PathBuf>,

    /// URL prefix to strip when mapping to local (e.g., https://ucp.dev/draft)
    #[arg(long, requires = "schema_local_base")]
    schema_remote_base: Option<String>,

    /// Output file (stdout if not specified)
    #[arg(long)]
    output: Option<PathBuf>,

    /// Pretty-print JSON output
    #[arg(long)]
    pretty: bool,

    /// Print pipeline stages to stderr for debugging
    #[arg(long, short)]
    verbose: bool,
}

#[derive(Args)]
struct LintArgs {
    /// File or directory to lint
    path: PathBuf,

    /// Output format: text (default) or json
    #[arg(long, default_value = "text")]
    format: String,

    /// Treat warnings as errors
    #[arg(long)]
    strict: bool,

    /// Suppress per-file progress output; the final summary is still printed
    #[arg(long, short)]
    quiet: bool,
}

#[derive(Args)]
struct CodegenOutputArgs {
    /// Output file path (emits JSON to stdout if omitted)
    #[arg(long, short = 'o')]
    output: Option<PathBuf>,

    /// Pretty-print JSON output (defaults to true; use --pretty=false for compact)
    #[arg(
        long,
        default_value_t = true,
        num_args = 0..=1,
        default_missing_value = "true",
        action = clap::ArgAction::Set
    )]
    pretty: bool,
}

#[derive(Args)]
struct GenerateTypesArgs {
    #[command(flatten)]
    layered_args: LayeredArgs,

    /// Path or URL to a UCP discovery profile (e.g. profile.json or https://allbirds.com/.well-known/ucp)
    #[arg(long, short = 'p')]
    profile: Option<String>,

    /// Explicit capability FQDN to include in directory mode (repeatable or comma-separated, e.g. dev.ucp.shopping.checkout)
    #[arg(
        long = "capability",
        alias = "capabilities",
        value_delimiter = ',',
        conflicts_with = "profile"
    )]
    capabilities: Vec<String>,

    /// Explicit capability extension FQDN to include and compose in directory mode (repeatable or comma-separated, e.g. dev.ucp.shopping.fulfillment)
    #[arg(
        long = "extension",
        alias = "extensions",
        value_delimiter = ',',
        conflicts_with = "profile"
    )]
    extensions: Vec<String>,

    /// Local directory containing UCP JSON schema files (mutually exclusive with --profile)
    #[arg(
        long,
        short = 's',
        conflicts_with = "profile",
        required_unless_present = "profile"
    )]
    schema_dir: Option<PathBuf>,

    /// Scope --schema-dir to one vertical (e.g. shopping, food, lodging) plus common/ and transports/
    #[arg(long, conflicts_with = "profile", requires = "schema_dir")]
    vertical: Option<String>,

    #[command(flatten)]
    out: CodegenOutputArgs,
}

#[derive(Args, Default)]
struct LayeredArgs {
    /// Emit exact modular singleton views, leaving the flat default unchanged.
    #[arg(long, requires_all = ["out_dir", "op"], conflicts_with = "output")]
    layered: bool,
    /// Fresh or empty destination outside all input trees.
    #[arg(long, requires = "layered")]
    out_dir: Option<PathBuf>,
    /// Explicit operation, or repeat CAPABILITY=OP for heterogeneous roots.
    #[arg(long, requires = "layered")]
    op: Vec<String>,
    #[arg(long, requires = "layered", conflicts_with = "response")]
    request: bool,
    #[arg(long, requires = "layered", conflicts_with = "request")]
    response: bool,
    #[arg(long = "def", requires = "layered")]
    definition: Vec<String>,
    /// Entry identifier; for multiple roots a declared-capability prefix is added.
    #[arg(long, requires = "layered", default_value = "Operation")]
    entry: String,
    /// Select the separate neutral-anyOf DTO view instead of exact documents.
    #[arg(long, requires = "layered")]
    dto_view: bool,
    #[arg(long, requires = "layered")]
    schema_local_base: Option<PathBuf>,
    #[arg(long, requires = "schema_local_base")]
    schema_remote_base: Option<String>,
}

#[derive(Args)]
struct GenerateOpenapiArgs {
    /// Path or URL to a UCP discovery profile declaring a REST service binding
    #[arg(long, short = 'p')]
    profile: Option<String>,

    /// Local directory containing UCP JSON schema files (mutually exclusive with --profile)
    #[arg(long, short = 's', requires = "vertical")]
    schema_dir: Option<PathBuf>,

    /// Vertical directory slug to compile with --schema-dir (e.g. shopping, food, lodging)
    #[arg(long, conflicts_with = "profile", requires = "schema_dir")]
    vertical: Option<String>,

    /// Optional service FQDN filter when multiple REST services are present (e.g. dev.ucp.shopping)
    #[arg(long)]
    service: Option<String>,

    /// Base server URL injected into servers (overrides the REST service endpoint)
    #[arg(long)]
    server_url: Option<String>,

    #[command(flatten)]
    out: CodegenOutputArgs,
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    let result = match cli.command {
        Commands::GenerateMcp(args) => run_generate_mcp(args),
        Commands::Export(args) => run_export(args),
        Commands::Resolve(args) => run_resolve(args),
        Commands::Compose(args) => run_compose(args),
        Commands::Validate(args) => run_validate(args),
        Commands::Lint(args) => run_lint(args),
        Commands::GenerateTypes(args) => run_generate_types(args),
        Commands::GenerateOpenapi(args) => run_generate_openapi(args),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(code) => ExitCode::from(code),
    }
}

fn local_profile_path(source: &str) -> Result<Option<PathBuf>, &'static str> {
    if cfg!(windows)
        && !source.get(1..).is_some_and(|rest| rest.starts_with("://"))
        && matches!(
            Path::new(source).components().next(),
            Some(std::path::Component::Prefix(_))
        )
    {
        return Ok(Some(PathBuf::from(source)));
    }
    match url::Url::parse(source) {
        Ok(uri) if uri.scheme() == "file" => Ok(Some(
            uri.to_file_path()
                .map_err(|()| "invalid profile file URI")?,
        )),
        Ok(_) => Ok(None),
        Err(_) => Ok(Some(PathBuf::from(source))),
    }
}

fn run_generate_mcp(args: McpArgs) -> Result<(), u8> {
    use ucp_schema::{
        compiler::{Acquirer, AcquisitionPolicy},
        mcp::{generate_directory, generate_profile, GenerateMcpOptions},
    };
    let compile = || -> Result<serde_json::Value, Box<dyn std::error::Error>> {
        let mut roots = Vec::new();
        if let Some(base) = &args.schema_local_base {
            roots.push(base.clone());
        }
        if let Some(dir) = &args.schema_dir {
            roots.push(dir.clone());
        }
        if let Some(profile) = &args.profile {
            if let Some(path) = local_profile_path(profile)? {
                let path = path.canonicalize()?;
                roots.push(path.parent().ok_or("profile has no parent")?.to_path_buf());
            }
        }
        let mut policy = AcquisitionPolicy::new(roots, false)?;
        if let (Some(remote), Some(local)) = (&args.schema_remote_base, &args.schema_local_base) {
            policy = policy.with_mirror(remote, local)?;
        }
        let acquirer = Acquirer::new(policy);
        let options = GenerateMcpOptions {
            omit_meta: args.omit_meta,
            include_output_schemas: args.include_output_schemas,
            compact: !args.no_compact && args.tool_profile.is_none(),
        };
        let exact = if let Some(profile) = &args.profile {
            generate_profile(&acquirer, profile, &options)?
        } else {
            generate_directory(
                &acquirer,
                args.schema_dir.as_deref().ok_or("missing directory")?,
                args.vertical.as_deref().ok_or("missing vertical")?,
                &args.capability,
                &args.extension,
                &options,
            )?
        };
        Ok(if args.tool_profile.is_some() {
            ucp_schema::mcp::project_tool_core_tools(exact)?
        } else {
            exact
        })
    };
    let value = compile().map_err(|e| {
        eprintln!("Error: {e}");
        1u8
    })?;
    let text = serde_json::to_string_pretty(&value).map_err(|e| {
        eprintln!("Error: {e}");
        1u8
    })?;
    if let Some(path) = args.output {
        std::fs::write(path, format!("{text}\n")).map_err(|e| {
            eprintln!("Error: {e}");
            1u8
        })?;
    } else {
        println!("{text}");
    }
    Ok(())
}

fn run_export(args: ExportArgs) -> Result<(), u8> {
    use ucp_schema::compiler::{link, SourceStoreBuilder};
    let canonical = args.schema.canonicalize().map_err(|e| {
        report_error(false, &e.to_string());
        2u8
    })?;
    let schema = load_schema(&canonical).map_err(cli_err(false))?;
    let base = args.base_uri.unwrap_or_else(|| {
        url::Url::from_file_path(&canonical)
            .expect("absolute input path")
            .to_string()
    });
    let mut builder = SourceStoreBuilder::new();
    let source = builder.add_document(canonical.display().to_string(), schema);
    builder.register_schema(source, &args.schema_pointer, base);
    let result = (|| {
        let store = builder.build()?;
        link(store.select(
            source,
            args.pointer.as_deref().unwrap_or(&args.schema_pointer),
        )?)
    })()
    .map_err(|e| {
        report_error(false, &e.to_string());
        1u8
    })?;
    write_json_output(result.as_value(), args.output, args.pretty)
}

/// Resolve a schema for a specific direction and operation.
///
/// Auto-detects input type: if the input is a self-describing payload (has
/// ucp.capabilities or meta.profile), composes schemas first then resolves.
/// Otherwise resolves the schema directly.
fn run_resolve(args: ResolveArgs) -> Result<(), u8> {
    if args.verbose {
        eprintln!("[load] reading {}", args.schema);
    }
    let mut input = load_schema_auto(&args.schema).map_err(cli_err(false))?;

    // Auto-detect: is this a payload (needs compose) or a schema (resolve directly)?
    let detected = detect_direction(&input);

    // Flag validation: --bundle only applies to schema file input, not payloads
    if detected.is_some() && args.bundle {
        report_error(false, "--bundle does not apply to payload input (schemas are auto-composed from capabilities). Remove --bundle, or pass a schema file instead of a payload.");
        return Err(2);
    }

    let schema = if detected.is_some() {
        // Input is a self-describing payload: compose schemas from capabilities
        let config = SchemaBaseConfig {
            local_base: args.schema_local_base.as_deref(),
            remote_base: args.schema_remote_base.as_deref(),
        };
        if args.verbose {
            verbose_capabilities(&input, &config);
            eprintln!("[compose] composing schemas from payload capabilities");
        }
        compose_from_payload(&input, &config).map_err(cli_err(false))?
    } else {
        if args.verbose {
            eprintln!("[detect] input is a schema file (no ucp.capabilities)");
        }
        // Input is a schema file: bundle $refs if requested
        if args.bundle {
            if args.verbose {
                match (
                    args.schema_local_base.as_deref(),
                    args.schema_remote_base.as_deref(),
                ) {
                    (Some(local), Some(remote)) => eprintln!(
                        "[bundle] inlining $ref pointers (mapping {} -> {})",
                        remote,
                        local.display()
                    ),
                    _ => eprintln!("[bundle] inlining $ref pointers"),
                }
            }
            bundle_local_refs(
                &mut input,
                &args.schema,
                args.schema_local_base.as_deref(),
                args.schema_remote_base.as_deref(),
                false,
            )?;
        }
        input
    };

    // Direction: explicit flag > auto-inferred from payload > require explicit
    let direction = determine_direction(args.request, args.response, detected.map(Direction::from))
        .ok_or_else(|| {
            report_error(
                false,
                "--request or --response is required for schema input",
            );
            2u8
        })?;

    let options = ResolveOptions::new(direction, &args.op)
        .strict(args.strict)
        .include_future(args.include_future)
        .def_name(args.def);
    if args.verbose {
        let mut flags = Vec::new();
        if args.strict {
            flags.push("strict");
        }
        if args.include_future {
            flags.push("include-future");
        }
        let suffix = if flags.is_empty() {
            String::new()
        } else {
            format!(" ({})", flags.join(", "))
        };
        eprintln!(
            "[resolve] resolving for {}/{}{}",
            direction.dir_str(),
            args.op,
            suffix
        );
    }
    let resolved = resolve(&schema, &options).map_err(cli_err(false))?;

    // `resolve` defaults to emitting the full resolved schema (container $defs
    // intact). Only an explicit --def slices to a single $def; auto-derivation
    // is a validate-time concern, so standalone `resolve` never auto-selects.
    let output_value = if options.def_name.is_some() {
        select_operation_schema(&resolved, &options).map_err(cli_err(false))?
    } else {
        resolved
    };

    write_json_output(&output_value, args.output, args.pretty)
}

/// Pure composition: merge capability schemas from a self-describing payload.
/// Output preserves UCP annotations (no resolve step).
fn run_compose(args: ComposeArgs) -> Result<(), u8> {
    if args.verbose {
        eprintln!("[load] reading {}", args.payload.display());
    }
    let payload = load_schema(&args.payload).map_err(cli_err_ctx(false, "loading payload"))?;

    // Verify input is a self-describing payload
    if detect_direction(&payload).is_none() {
        report_error(false, "input is not a self-describing payload (missing ucp.capabilities or meta.profile). Use `resolve` for schema files.");
        return Err(2);
    }

    let config = SchemaBaseConfig {
        local_base: args.schema_local_base.as_deref(),
        remote_base: args.schema_remote_base.as_deref(),
    };
    if args.verbose {
        verbose_capabilities(&payload, &config);
        eprintln!("[compose] composing schemas (annotations preserved)");
    }
    let schema = compose_from_payload(&payload, &config).map_err(cli_err(false))?;

    write_json_output(&schema, args.output, args.pretty)
}

fn bundle_explicit_schema_refs(
    schema: &mut serde_json::Value,
    source: &str,
    schema_local_base: Option<&Path>,
    schema_remote_base: Option<&str>,
    json_output: bool,
) -> Result<(), u8> {
    #[cfg(feature = "remote")]
    if is_url(source) {
        return bundle_refs_remote(schema, source)
            .map_err(cli_err_ctx(json_output, "bundling refs"));
    }
    bundle_local_refs(
        schema,
        source,
        schema_local_base,
        schema_remote_base,
        json_output,
    )
}

fn run_validate(args: ValidateArgs) -> Result<(), u8> {
    let json_output = args.json;

    // Note: --schema-local-base/--schema-remote-base apply to both modes:
    // - Self-describing: passed to compose for capability schema URL resolution
    // - Explicit --schema: used for URL-to-local mapping when bundling $ref values

    let config = SchemaBaseConfig {
        local_base: args.schema_local_base.as_deref(),
        remote_base: args.schema_remote_base.as_deref(),
    };

    // Load payload file or stdin
    if args.verbose {
        if args.payload.as_os_str() == "-" {
            eprintln!("[load] reading payload from stdin");
        } else {
            eprintln!("[load] reading payload {}", args.payload.display());
        }
    }
    let payload_file =
        load_payload(&args.payload).map_err(cli_err_ctx(json_output, "loading payload"))?;

    // Determine validation mode and extract actual payload to validate:
    // 1. --profile: REST pattern, payload is raw object
    // 2. --schema: explicit schema, payload is raw object
    // 3. JSONRPC: meta.profile in payload, extract nested payload
    // 4. Response: ucp.capabilities in payload, payload is self-describing
    let (schema, payload, direction) = if let Some(ref profile) = args.profile {
        // REST pattern: --profile flag provides profile URL, payload is raw
        if args.verbose {
            eprintln!("[detect] REST pattern: using --profile {}", profile);
        }
        let direction =
            determine_direction(args.request, args.response, None).unwrap_or(Direction::Request);

        let capabilities =
            extract_capabilities_from_profile(profile, &config).map_err(cli_err(json_output))?;

        if args.verbose {
            eprintln!(
                "[compose] composing {} capability schemas from profile",
                capabilities.len()
            );
        }
        let schema = compose_schema(&capabilities, &config).map_err(cli_err(json_output))?;

        (schema, payload_file, direction)
    } else if let Some(ref source) = args.schema {
        // Explicit schema: try to infer direction from payload
        if args.verbose {
            eprintln!("[load] using explicit schema: {}", source);
        }
        let inferred = detect_direction(&payload_file).map(Direction::from);
        let direction = determine_direction(args.request, args.response, inferred)
            .unwrap_or(Direction::Request);

        let mut schema =
            load_schema_auto(source).map_err(cli_err_ctx(json_output, "loading schema"))?;

        // Bundle refs based on source type and available mappings
        bundle_explicit_schema_refs(
            &mut schema,
            source,
            args.schema_local_base.as_deref(),
            args.schema_remote_base.as_deref(),
            json_output,
        )?;

        (schema, payload_file, direction)
    } else {
        // Self-describing mode - detect from payload structure
        match detect_direction(&payload_file) {
            Some(DetectedDirection::Response) => {
                // Response: ucp.capabilities, compose and validate full payload
                if args.verbose {
                    verbose_capabilities(&payload_file, &config);
                    eprintln!("[compose] composing schemas from payload capabilities");
                }
                let direction =
                    determine_direction(args.request, args.response, Some(Direction::Response))
                        .unwrap_or(Direction::Response);
                let schema =
                    compose_from_payload(&payload_file, &config).map_err(cli_err(json_output))?;
                (schema, payload_file, direction)
            }
            Some(DetectedDirection::Request) => {
                // JSONRPC request: meta.profile, extract nested payload
                let direction =
                    determine_direction(args.request, args.response, Some(Direction::Request))
                        .unwrap_or(Direction::Request);

                // Get profile URL from meta.profile
                let profile = payload_file
                    .get("meta")
                    .and_then(|m| m.get("profile"))
                    .and_then(|p| p.as_str())
                    .ok_or_else(|| {
                        report_error(json_output, "JSONRPC request missing meta.profile");
                        2u8
                    })?;

                if args.verbose {
                    eprintln!("[detect] JSONRPC request: fetching profile {}", profile);
                }

                let capabilities = extract_capabilities_from_profile(profile, &config)
                    .map_err(cli_err(json_output))?;

                // Extract actual payload from envelope (e.g., "checkout" key)
                let (nested_payload, _key) = extract_jsonrpc_payload(&payload_file, &capabilities)
                    .map_err(cli_err(json_output))?;

                if args.verbose {
                    eprintln!(
                        "[compose] composing {} capability schemas from profile",
                        capabilities.len()
                    );
                }
                let schema =
                    compose_schema(&capabilities, &config).map_err(cli_err(json_output))?;

                (schema, nested_payload.clone(), direction)
            }
            None => {
                report_error(
                    json_output,
                    "cannot infer direction: payload has no ucp.capabilities (response) or meta.profile (request). Use --schema, --profile, --request, or --response.",
                );
                return Err(2);
            }
        }
    };

    let options = ResolveOptions::new(direction, args.op)
        .strict(args.strict)
        .def_name(args.def);
    if args.verbose {
        eprintln!(
            "[resolve] resolving for {}/{}",
            direction.dir_str(),
            options.operation
        );
        eprintln!("[validate] validating payload against resolved schema");
    }

    match validate(&schema, &payload, &options) {
        Ok(()) => {
            if json_output {
                println!(r#"{{"valid":true}}"#);
            } else {
                println!("Valid");
            }
            Ok(())
        }
        Err(ValidateError::Invalid { errors, .. }) => {
            if json_output {
                let output = serde_json::json!({
                    "valid": false,
                    "errors": errors
                });
                println!("{}", output);
            } else {
                eprintln!("Validation failed:");
                for error in errors {
                    eprintln!("  {}", error);
                }
            }
            Err(1)
        }
        Err(e) => {
            report_error(json_output, &e.to_string());
            Err(e.exit_code() as u8)
        }
    }
}

fn load_payload(path: &Path) -> Result<serde_json::Value, ResolveError> {
    if path.as_os_str() == "-" {
        let content = std::io::read_to_string(std::io::stdin()).map_err(|source| {
            ResolveError::ReadError {
                path: PathBuf::from("-"),
                source,
            }
        })?;
        return load_schema_str(&content);
    }
    load_schema(path)
}

fn run_generate_types(args: GenerateTypesArgs) -> Result<(), u8> {
    if args.layered_args.layered {
        return run_layered_types(
            args.layered_args,
            args.profile,
            args.schema_dir,
            args.vertical,
            args.capabilities,
            args.extensions,
        );
    }
    if let (Some(dir), Some(out)) = (&args.schema_dir, &args.out.output) {
        validate_output_outside_schema_dir(dir, out, false)?;
    }
    let mut options = GenerateTypesOptions::new()
        .capabilities(args.capabilities)
        .extensions(args.extensions);
    options.profile = args.profile;
    options.schema_dir = args.schema_dir;
    options.vertical = args.vertical;
    let bundle = generate_types(&options).map_err(cli_err(false))?;
    write_json_output(&bundle, args.out.output, args.out.pretty)
}

fn run_layered_types(
    args: LayeredArgs,
    profile: Option<String>,
    directory: Option<PathBuf>,
    vertical: Option<String>,
    capabilities: Vec<String>,
    extensions: Vec<String>,
) -> Result<(), u8> {
    use ucp_schema::{
        compiler::{compile_layered_roots, dto_view, Acquirer, AcquisitionPolicy, OperationKey},
        mcp::{discover_directory, discover_profile},
    };
    let run = || -> Result<(), Box<dyn std::error::Error>> {
        let direction = determine_direction(args.request, args.response, None)
            .ok_or("layered requires --request or --response")?;
        let mut roots = Vec::new();
        if let Some(dir) = &directory {
            roots.push(dir.canonicalize()?);
        }
        if let Some(base) = &args.schema_local_base {
            roots.push(base.canonicalize()?);
        }
        if let Some(source) = &profile {
            if let Some(path) = local_profile_path(source)? {
                roots.push(
                    path.canonicalize()?
                        .parent()
                        .ok_or("no profile parent")?
                        .to_path_buf(),
                );
            }
        }
        let destination = args.out_dir.as_ref().ok_or("missing --out-dir")?;
        // Resolve the existing ancestor without creating anything; reject lexical
        // traversal first so relative and absolute destinations authorize identically.
        let absolute = if destination.is_absolute() {
            destination.clone()
        } else {
            std::env::current_dir()?.join(destination)
        };
        if absolute
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err("output traversal denied".into());
        }
        let mut ancestor = absolute.as_path();
        let mut tail = Vec::new();
        while !ancestor.exists() {
            tail.push(ancestor.file_name().ok_or("invalid output")?.to_owned());
            ancestor = ancestor.parent().ok_or("invalid output")?;
        }
        let mut resolved = ancestor.canonicalize()?;
        for part in tail.iter().rev() {
            resolved.push(part);
        }
        for root in &roots {
            if resolved.starts_with(root) || root.starts_with(&resolved) {
                return Err("output must not overlap any source tree (including ancestors)".into());
            }
        }
        let mut policy = AcquisitionPolicy::new(roots, cfg!(feature = "remote"))?;
        if let (Some(remote), Some(local)) = (&args.schema_remote_base, &args.schema_local_base) {
            policy = policy.with_mirror(remote, local)?;
        }
        let acquirer = Acquirer::new(policy);
        let active = if let Some(source) = &profile {
            discover_profile(&acquirer, source)?
        } else {
            discover_directory(
                &acquirer,
                directory.as_deref().ok_or("missing directory")?,
                vertical
                    .as_deref()
                    .ok_or("layered directory requires --vertical")?,
                &capabilities,
                &extensions,
            )?
        };
        fn mapped(
            values: &[String],
            capability: &str,
        ) -> Result<Option<String>, Box<dyn std::error::Error>> {
            let matches: Vec<_> = values
                .iter()
                .filter_map(|value| match value.split_once('=') {
                    Some((name, v)) if name == capability => Some(v),
                    Some(_) => None,
                    None => Some(value.as_str()),
                })
                .collect();
            if matches.len() > 1 || matches.first().is_some_and(|v| v.is_empty()) {
                return Err("duplicate or empty selector mapping".into());
            }
            Ok(matches.first().map(|v| (*v).to_owned()))
        }
        for selector in args.op.iter().chain(&args.definition) {
            if let Some((name, _)) = selector.split_once('=') {
                if !active.iter().any(|a| {
                    a.capabilities()
                        .iter()
                        .any(|c| c.extends.is_none() && c.name == name)
                }) {
                    return Err(format!("selector has no selected base capability: {name}").into());
                }
            }
        }
        let mut operations = Vec::new();
        for activation in &active {
            let base = activation
                .capabilities()
                .iter()
                .find(|c| c.extends.is_none())
                .ok_or("missing root")?;
            let operation = mapped(&args.op, &base.name)?
                .ok_or_else(|| format!("missing explicit operation for {}", base.name))?;
            let mut options = ResolveOptions::new(direction, operation);
            options.def_name = mapped(&args.definition, &base.name)?;
            operations.push(OperationKey {
                capability: base.name.clone(),
                version: base.version.clone(),
                entry: if active.len() == 1 {
                    args.entry.clone()
                } else {
                    format!("{}__{}", base.name.replace('.', "_"), args.entry)
                },
                options,
            });
        }
        let exact = compile_layered_roots(&acquirer, &active, &operations)?;
        if args.dto_view {
            dto_view(&exact).write(destination)?;
        } else {
            exact.write(destination)?;
        }
        Ok(())
    };
    run().map_err(|e| {
        eprintln!("Error: {e}");
        1
    })
}

fn validate_output_outside_schema_dir(
    schema_dir: &Path,
    output: &Path,
    openapi: bool,
) -> Result<(), u8> {
    let allowed = |n: &str| {
        if openapi {
            n == "openapi.json" || n.ends_with(".openapi.json")
        } else {
            n.ends_with(".types.json")
        }
    };
    if output
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(allowed)
    {
        return Ok(());
    }
    let hint = if openapi {
        ".openapi.json"
    } else {
        ".types.json"
    };
    let resolved_dir = resolve_path_for_prefix_check(schema_dir);
    let resolved_out = resolve_path_for_prefix_check(output);
    if resolved_out.starts_with(&resolved_dir) {
        eprintln!(
            "Error: output file inside --schema-dir must end with '{hint}' so subsequent directory scans ignore it: {}",
            output.display()
        );
        return Err(2);
    }
    Ok(())
}

fn resolve_path_for_prefix_check(p: &Path) -> PathBuf {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| p.to_path_buf(), |cwd| cwd.join(p))
    };
    let mut normalized = PathBuf::new();
    for comp in abs.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            c => normalized.push(c.as_os_str()),
        }
    }
    normalized
        .canonicalize()
        .ok()
        .or_else(|| {
            let parent = normalized.parent()?.canonicalize().ok()?;
            Some(parent.join(normalized.file_name()?))
        })
        .unwrap_or(normalized)
}

fn run_generate_openapi(args: GenerateOpenapiArgs) -> Result<(), u8> {
    if let (Some(dir), Some(out)) = (&args.schema_dir, &args.out.output) {
        validate_output_outside_schema_dir(dir, out, true)?;
    }
    let mut options = GenerateOpenApiOptions::default();
    options.profile = args.profile;
    options.schema_dir = args.schema_dir;
    options.vertical = args.vertical;
    if let Some(svc) = args.service {
        options = options.service(svc);
    }
    if let Some(url) = args.server_url {
        options = options.server_url(url);
    }
    let spec = generate_openapi(&options).map_err(cli_err(false))?;
    write_json_output(&spec, args.out.output, args.out.pretty)
}

/// Shared helper: serialize JSON and write to output or stdout.
fn write_json_output<T: serde::Serialize + ?Sized>(
    value: &T,
    output: Option<PathBuf>,
    pretty: bool,
) -> Result<(), u8> {
    let json = if pretty {
        serde_json::to_string_pretty(value)
    } else {
        serde_json::to_string(value)
    }
    .map_err(|e| {
        eprintln!("Error serializing output: {}", e);
        2u8
    })?;

    match output {
        Some(path) => {
            std::fs::write(&path, &json).map_err(|e| {
                eprintln!("Error writing to {}: {}", path.display(), e);
                3u8
            })?;
        }
        None => {
            println!("{}", json);
        }
    }

    Ok(())
}

/// Print capability details to stderr for --verbose mode.
/// Best-effort: silently skips if extraction fails (errors surface later).
fn verbose_capabilities(payload: &serde_json::Value, config: &SchemaBaseConfig) {
    if let Ok(caps) = extract_capabilities(payload, config) {
        let roots = caps.iter().filter(|c| c.extends.is_none()).count();
        let exts = caps.len() - roots;
        eprintln!(
            "[detect] payload with {} capabilities ({} root, {} extensions)",
            caps.len(),
            roots,
            exts
        );
        for cap in &caps {
            let kind = if cap.extends.is_some() { "ext" } else { "root" };
            eprintln!("[detect]   {} {} → {}", kind, cap.name, cap.schema_url);
        }
    }
}

/// Bundle refs for a local schema file.
fn bundle_local_refs(
    schema: &mut serde_json::Value,
    source: &str,
    schema_local_base: Option<&Path>,
    schema_remote_base: Option<&str>,
    json_output: bool,
) -> Result<(), u8> {
    let schema_dir = Path::new(source).parent().unwrap_or(Path::new("."));

    if let (Some(local_base), Some(remote_base)) = (schema_local_base, schema_remote_base) {
        bundle_refs_with_url_mapping(schema, schema_dir, local_base, remote_base)
            .map_err(cli_err_ctx(json_output, "bundling refs"))?;
    } else {
        bundle_refs(schema, schema_dir).map_err(cli_err_ctx(json_output, "bundling refs"))?;
    }

    Ok(())
}

/// Output an error message in plain text or JSON format.
///
/// Uses same shape as validation errors for consistent API:
/// `{"valid": false, "errors": [{"path": "", "message": "..."}]}`
fn report_error(json_output: bool, msg: &str) {
    if json_output {
        let output = serde_json::json!({
            "valid": false,
            "errors": [{"path": "", "message": msg}]
        });
        println!("{}", output);
    } else {
        eprintln!("Error: {}", msg);
    }
}

fn run_lint(args: LintArgs) -> Result<(), u8> {
    use ucp_schema::Severity;

    if !matches!(args.format.as_str(), "text" | "json") {
        eprintln!(
            "Error: unsupported lint output format: {}. Use 'text' or 'json'.",
            args.format
        );
        return Err(2);
    }

    if !args.path.exists() {
        eprintln!("Error: path not found: {}", args.path.display());
        return Err(2);
    }

    let result = lint(&args.path, args.strict);

    if args.format == "json" {
        write_json_output(&result, None, true)?;
    } else {
        // Text output
        if !args.quiet {
            println!("Linting {} ...\n", args.path.display());
        }

        for file_result in &result.results {
            let status_icon = match file_result.status {
                FileStatus::Ok => "\x1b[32m✓\x1b[0m",
                FileStatus::Warning => "\x1b[33m⚠\x1b[0m",
                FileStatus::Error => "\x1b[31m✗\x1b[0m",
            };

            if !args.quiet || file_result.status != FileStatus::Ok {
                println!("  {} {}", status_icon, file_result.file.display());
            }

            for diag in &file_result.diagnostics {
                let color = match diag.severity {
                    Severity::Error => "\x1b[31m",
                    Severity::Warning => "\x1b[33m",
                };
                if !args.quiet || diag.severity == Severity::Error {
                    println!(
                        "    {}{}[{}]\x1b[0m: {} - {}",
                        color,
                        match diag.severity {
                            Severity::Error => "error",
                            Severity::Warning => "warning",
                        },
                        diag.code,
                        diag.path,
                        diag.message
                    );
                }
            }
        }

        println!();
        if result.is_ok() && (!args.strict || result.warnings == 0) {
            // Warnings do not fail a non-strict run, but omitting them from
            // the summary lets a log tail read "all passed" while warnings
            // scroll past above it.
            let warnings = match result.warnings {
                0 => String::new(),
                1 => " (1 warning)".to_string(),
                n => format!(" ({n} warnings)"),
            };
            println!(
                "\x1b[32m✓ {} files checked, all passed{}\x1b[0m",
                result.files_checked, warnings
            );
        } else {
            println!(
                "\x1b[31m✗ {} files checked: {} passed, {} failed ({} errors, {} warnings)\x1b[0m",
                result.files_checked, result.passed, result.failed, result.errors, result.warnings
            );
        }
    }

    if result.is_ok() && (!args.strict || result.warnings == 0) {
        Ok(())
    } else {
        Err(1)
    }
}
