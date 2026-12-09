//! UCP Schema CLI
//!
//! Command-line interface for resolving and validating UCP schemas.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
#[cfg(feature = "remote")]
use ucp_schema::is_url;
use ucp_schema::{
    bundle_refs, bundle_refs_with_url_mapping, compose_from_payload, compose_schema,
    detect_direction, export_schema, extract_capabilities, extract_capabilities_from_profile,
    extract_jsonrpc_payload, generate_layered_types, generate_mcp, generate_openapi,
    generate_types, lint, load_schema, load_schema_auto, load_schema_str, resolve,
    select_operation_schema, validate, write_layered_bundle, CodegenError, ComposeError,
    DetectedDirection, Direction, FileStatus, GenerateMcpOptions, GenerateOpenApiOptions,
    GenerateTypesOptions, ResolveError, ResolveOptions, SchemaBaseConfig, ValidateError,
};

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

#[cfg(feature = "remote")]
use ucp_schema::bundle_refs_remote;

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
    /// Resolve a schema for a specific direction and operation.
    /// Accepts a schema file or a self-describing payload (auto-composes if payload detected).
    Resolve {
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
    },

    /// Export a self-contained schema with only document-local references
    Export {
        /// Local schema file to export (no loading, composition, or resolution)
        schema: PathBuf,

        /// Output file (stdout if not specified)
        #[arg(long, short = 'o')]
        output: Option<PathBuf>,

        /// Pretty-print JSON output
        #[arg(long)]
        pretty: bool,
    },

    /// Validate a payload against a resolved schema
    Validate {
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
    },

    /// Compose capability schemas from a self-describing payload (annotations preserved)
    Compose {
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
    },

    /// Lint schema files for errors (syntax, broken refs, invalid annotations)
    Lint {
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
    },

    /// Generate a self-contained JSON Schema 2020-12 type bundle ($defs) from a UCP profile or capability set
    #[command(name = "generate-types")]
    GenerateTypes {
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

        /// Local directory for offline URL resolution in --profile mode
        #[arg(long, requires = "profile", conflicts_with = "schema_dir")]
        schema_local_base: Option<PathBuf>,

        /// URL prefix to strip when mapping profile schema URLs onto --schema-local-base
        #[arg(long, requires = "schema_local_base")]
        schema_remote_base: Option<String>,

        /// Prune ambient protocol $defs not reachable from active capabilities and ErrorResponse
        #[arg(long)]
        prune_ambient: bool,

        /// Emit 1 + N layered output (manifest.json, schemas/base/types.json, schemas/extensions/<fqdn>.json)
        #[arg(long, requires = "out_dir", conflicts_with = "output")]
        layered: bool,

        /// Output directory for --layered mode
        #[arg(long, requires = "layered", conflicts_with = "output")]
        out_dir: Option<PathBuf>,

        /// In --layered mode, copy referenced shared leaf $defs from base into each extension file
        #[arg(long, requires = "layered")]
        self_contained_extensions: bool,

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
    },

    /// Generate an OpenAPI 3.1.0 specification from a UCP discovery profile or vertical schema directory
    #[command(
        name = "generate-openapi",
        group(clap::ArgGroup::new("src").required(true).args(["profile", "schema_dir"]))
    )]
    GenerateOpenapi {
        /// Path or URL to a UCP discovery profile declaring a REST service binding
        #[arg(long, short = 'p')]
        profile: Option<String>,

        /// Local directory containing UCP JSON schema files (mutually exclusive with --profile)
        #[arg(long, short = 's', requires = "vertical")]
        schema_dir: Option<PathBuf>,

        /// Vertical directory slug to compile with --schema-dir (e.g. shopping, food, lodging)
        #[arg(long, conflicts_with = "profile", requires = "schema_dir")]
        vertical: Option<String>,

        /// Local directory for offline URL resolution in --profile mode
        #[arg(long, requires = "profile", conflicts_with = "schema_dir")]
        schema_local_base: Option<PathBuf>,

        /// URL prefix to strip when mapping profile schema/service URLs onto --schema-local-base
        #[arg(long, requires = "schema_local_base")]
        schema_remote_base: Option<String>,

        /// Optional service FQDN filter when multiple REST services are present (e.g. dev.ucp.shopping)
        #[arg(long)]
        service: Option<String>,

        /// Base server URL injected into servers (overrides the REST service endpoint)
        #[arg(long)]
        server_url: Option<String>,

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
    },

    /// Generate self-contained, host-safe MCP tool schemas from a UCP discovery profile or vertical schema directory
    #[command(
        name = "generate-mcp",
        group(clap::ArgGroup::new("src").required(true).args(["profile", "schema_dir"]))
    )]
    GenerateMcp {
        /// Path or URL to a UCP discovery profile declaring an MCP service binding
        #[arg(long, short = 'p')]
        profile: Option<String>,

        /// Local directory containing UCP JSON schema files (mutually exclusive with --profile)
        #[arg(long, short = 's', requires = "vertical")]
        schema_dir: Option<PathBuf>,

        /// Vertical directory slug to compile with --schema-dir (e.g. shopping, food, lodging)
        #[arg(long, conflicts_with = "profile", requires = "schema_dir")]
        vertical: Option<String>,

        /// Explicit capability FQDN to include in directory mode (repeatable or comma-separated)
        #[arg(
            long = "capability",
            alias = "capabilities",
            value_delimiter = ',',
            conflicts_with = "profile",
            requires = "schema_dir"
        )]
        capabilities: Vec<String>,

        /// Explicit capability extension FQDN to include in directory mode (repeatable or comma-separated)
        #[arg(
            long = "extension",
            alias = "extensions",
            value_delimiter = ',',
            conflicts_with = "profile",
            requires = "schema_dir"
        )]
        extensions: Vec<String>,

        /// Local directory for offline URL resolution in --profile mode
        #[arg(long, requires = "profile", conflicts_with = "schema_dir")]
        schema_local_base: Option<PathBuf>,

        /// URL prefix to strip when mapping profile schema/service URLs onto --schema-local-base
        #[arg(long, requires = "schema_local_base")]
        schema_remote_base: Option<String>,

        /// Optional service FQDN filter when multiple MCP services are present (e.g. dev.ucp.shopping)
        #[arg(long)]
        service: Option<String>,

        /// Include compiled outputSchema per tool (omitted by default)
        #[arg(long)]
        include_output_schemas: bool,

        /// Disable lossless MCP schema compaction (emit raw composed schemas)
        #[arg(long)]
        no_compact: bool,

        /// Omit the UCP OpenRPC `meta` parameter from emitted tool inputSchemas
        #[arg(long)]
        omit_meta: bool,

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
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    let result = match cli.command {
        Commands::Resolve {
            schema,
            request,
            response,
            op,
            def,
            output,
            pretty,
            bundle,
            schema_local_base,
            schema_remote_base,
            strict,
            include_future,
            verbose,
        } => run_resolve(
            &schema,
            request,
            response,
            op,
            def,
            output,
            pretty,
            bundle,
            schema_local_base,
            schema_remote_base,
            strict,
            include_future,
            verbose,
        ),

        Commands::Compose {
            payload,
            schema_local_base,
            schema_remote_base,
            output,
            pretty,
            verbose,
        } => run_compose(
            &payload,
            schema_local_base,
            schema_remote_base,
            output,
            pretty,
            verbose,
        ),

        Commands::Export {
            schema,
            output,
            pretty,
        } => run_export(&schema, output, pretty),

        Commands::Validate {
            payload,
            schema,
            schema_local_base,
            schema_remote_base,
            profile,
            request,
            response,
            op,
            def,
            json,
            strict,
            verbose,
        } => run_validate(ValidateArgs {
            payload,
            schema,
            schema_local_base,
            schema_remote_base,
            profile,
            request,
            response,
            op,
            def,
            json_output: json,
            strict,
            verbose,
        }),

        Commands::Lint {
            path,
            format,
            strict,
            quiet,
        } => run_lint(&path, &format, strict, quiet),

        Commands::GenerateTypes {
            profile,
            capabilities,
            extensions,
            schema_dir,
            vertical,
            schema_local_base,
            schema_remote_base,
            prune_ambient,
            layered,
            out_dir,
            self_contained_extensions,
            output,
            pretty,
        } => run_generate_types(GenerateTypesArgs {
            profile,
            capabilities,
            extensions,
            schema_dir,
            vertical,
            schema_local_base,
            schema_remote_base,
            prune_ambient,
            layered,
            out_dir,
            self_contained_extensions,
            output,
            pretty,
        }),

        Commands::GenerateOpenapi {
            profile,
            schema_dir,
            vertical,
            schema_local_base,
            schema_remote_base,
            service,
            server_url,
            output,
            pretty,
        } => run_generate_openapi(GenerateOpenapiArgs {
            profile,
            schema_dir,
            vertical,
            schema_local_base,
            schema_remote_base,
            service,
            server_url,
            output,
            pretty,
        }),

        Commands::GenerateMcp {
            profile,
            schema_dir,
            vertical,
            capabilities,
            extensions,
            schema_local_base,
            schema_remote_base,
            service,
            include_output_schemas,
            no_compact,
            omit_meta,
            output,
            pretty,
        } => run_generate_mcp(GenerateMcpArgs {
            profile,
            schema_dir,
            vertical,
            capabilities,
            extensions,
            schema_local_base,
            schema_remote_base,
            service,
            include_output_schemas,
            no_compact,
            omit_meta,
            output,
            pretty,
        }),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(code) => ExitCode::from(code),
    }
}

/// Resolve a schema for a specific direction and operation.
///
/// Auto-detects input type: if the input is a self-describing payload (has
/// ucp.capabilities or meta.profile), composes schemas first then resolves.
/// Otherwise resolves the schema directly.
#[allow(clippy::too_many_arguments)]
fn run_resolve(
    schema_source: &str,
    request: bool,
    response: bool,
    op: String,
    def: Option<String>,
    output: Option<PathBuf>,
    pretty: bool,
    bundle: bool,
    schema_local_base: Option<PathBuf>,
    schema_remote_base: Option<String>,
    strict: bool,
    include_future: bool,
    verbose: bool,
) -> Result<(), u8> {
    if verbose {
        eprintln!("[load] reading {}", schema_source);
    }
    let mut input = load_schema_auto(schema_source).map_err(cli_err(false))?;

    // Auto-detect: is this a payload (needs compose) or a schema (resolve directly)?
    let detected = detect_direction(&input);

    // Flag validation: --bundle only applies to schema file input, not payloads
    if detected.is_some() && bundle {
        report_error(false, "--bundle does not apply to payload input (schemas are auto-composed from capabilities). Remove --bundle, or pass a schema file instead of a payload.");
        return Err(2);
    }

    let schema = if detected.is_some() {
        // Input is a self-describing payload — compose schemas from capabilities
        let config = SchemaBaseConfig {
            local_base: schema_local_base.as_deref(),
            remote_base: schema_remote_base.as_deref(),
        };
        if verbose {
            verbose_capabilities(&input, &config);
            eprintln!("[compose] composing schemas from payload capabilities");
        }
        compose_from_payload(&input, &config).map_err(cli_err(false))?
    } else {
        if verbose {
            eprintln!("[detect] input is a schema file (no ucp.capabilities)");
        }
        // Input is a schema file — bundle $refs if requested
        if bundle {
            if verbose {
                match (schema_local_base.as_deref(), schema_remote_base.as_deref()) {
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
                schema_source,
                &schema_local_base,
                &schema_remote_base,
                false,
            )?;
        }
        input
    };

    // Direction: explicit flag > auto-inferred from payload > require explicit
    let direction = determine_direction(request, response, detected.map(Direction::from))
        .ok_or_else(|| {
            report_error(
                false,
                "--request or --response is required for schema input",
            );
            2u8
        })?;

    let options = ResolveOptions::new(direction, &op)
        .strict(strict)
        .include_future(include_future)
        .def_name(def);
    if verbose {
        let mut flags = Vec::new();
        if strict {
            flags.push("strict");
        }
        if include_future {
            flags.push("include-future");
        }
        let suffix = if flags.is_empty() {
            String::new()
        } else {
            format!(" ({})", flags.join(", "))
        };
        eprintln!(
            "[resolve] resolving for {}/{}{}",
            direction
                .annotation_key()
                .strip_prefix("ucp_")
                .unwrap_or(direction.annotation_key()),
            op,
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

    write_json_output(&output_value, output, pretty)
}

/// Pure composition: merge capability schemas from a self-describing payload.
/// Output preserves UCP annotations (no resolve step).
fn run_compose(
    payload_path: &Path,
    schema_local_base: Option<PathBuf>,
    schema_remote_base: Option<String>,
    output: Option<PathBuf>,
    pretty: bool,
    verbose: bool,
) -> Result<(), u8> {
    if verbose {
        eprintln!("[load] reading {}", payload_path.display());
    }
    let payload = load_schema(payload_path).map_err(cli_err_ctx(false, "loading payload"))?;

    // Verify input is a self-describing payload
    if detect_direction(&payload).is_none() {
        report_error(false, "input is not a self-describing payload (missing ucp.capabilities or meta.profile). Use `resolve` for schema files.");
        return Err(2);
    }

    let config = SchemaBaseConfig {
        local_base: schema_local_base.as_deref(),
        remote_base: schema_remote_base.as_deref(),
    };
    if verbose {
        verbose_capabilities(&payload, &config);
        eprintln!("[compose] composing schemas (annotations preserved)");
    }
    let schema = compose_from_payload(&payload, &config).map_err(cli_err(false))?;

    write_json_output(&schema, output, pretty)
}

/// Pure representation export. Input is a local, already self-contained schema;
/// this command deliberately does not call bundling, composition, or resolution.
fn run_export(schema_path: &Path, output: Option<PathBuf>, pretty: bool) -> Result<(), u8> {
    let schema = load_schema(schema_path).map_err(cli_err_ctx(false, "loading schema"))?;
    let exported = export_schema(&schema).map_err(cli_err(false))?;
    write_json_output(&exported, output, pretty)
}

struct ValidateArgs {
    payload: PathBuf,
    schema: Option<String>,
    schema_local_base: Option<PathBuf>,
    schema_remote_base: Option<String>,
    profile: Option<String>,
    request: bool,
    response: bool,
    op: String,
    def: Option<String>,
    json_output: bool,
    strict: bool,
    verbose: bool,
}

fn run_validate(args: ValidateArgs) -> Result<(), u8> {
    let ValidateArgs {
        payload: payload_path,
        schema: schema_source,
        schema_local_base,
        schema_remote_base,
        profile: profile_url,
        request,
        response,
        op,
        def,
        json_output,
        strict,
        verbose,
    } = args;

    // Note: --schema-local-base/--schema-remote-base apply to both modes:
    // - Self-describing: passed to compose for capability schema URL resolution
    // - Explicit --schema: used for URL-to-local mapping when bundling $ref values

    let config = SchemaBaseConfig {
        local_base: schema_local_base.as_deref(),
        remote_base: schema_remote_base.as_deref(),
    };

    // Load payload file or stdin
    if verbose {
        if payload_path.as_os_str() == "-" {
            eprintln!("[load] reading payload from stdin");
        } else {
            eprintln!("[load] reading payload {}", payload_path.display());
        }
    }
    let payload_file =
        load_payload(&payload_path).map_err(cli_err_ctx(json_output, "loading payload"))?;

    // Determine validation mode and extract actual payload to validate:
    // 1. --profile: REST pattern, payload is raw object
    // 2. --schema: explicit schema, payload is raw object
    // 3. JSONRPC: meta.profile in payload, extract nested payload
    // 4. Response: ucp.capabilities in payload, payload is self-describing
    let (schema, payload, direction) = if let Some(ref profile) = profile_url {
        // REST pattern: --profile flag provides profile URL, payload is raw
        if verbose {
            eprintln!("[detect] REST pattern: using --profile {}", profile);
        }
        let direction = determine_direction(request, response, None).unwrap_or(Direction::Request);

        let capabilities =
            extract_capabilities_from_profile(profile, &config).map_err(cli_err(json_output))?;

        if verbose {
            eprintln!(
                "[compose] composing {} capability schemas from profile",
                capabilities.len()
            );
        }
        let schema = compose_schema(&capabilities, &config).map_err(cli_err(json_output))?;

        (schema, payload_file, direction)
    } else if let Some(ref source) = schema_source {
        // Explicit schema: try to infer direction from payload
        if verbose {
            eprintln!("[load] using explicit schema: {}", source);
        }
        let inferred = detect_direction(&payload_file).map(Direction::from);
        let direction =
            determine_direction(request, response, inferred).unwrap_or(Direction::Request);

        let mut schema =
            load_schema_auto(source).map_err(cli_err_ctx(json_output, "loading schema"))?;

        // Bundle refs based on source type and available mappings
        #[cfg(feature = "remote")]
        {
            if is_url(source) {
                bundle_refs_remote(&mut schema, source)
                    .map_err(cli_err_ctx(json_output, "bundling refs"))?;
            } else {
                bundle_local_refs(
                    &mut schema,
                    source,
                    &schema_local_base,
                    &schema_remote_base,
                    json_output,
                )?;
            }
        }
        #[cfg(not(feature = "remote"))]
        {
            bundle_local_refs(
                &mut schema,
                source,
                &schema_local_base,
                &schema_remote_base,
                json_output,
            )?;
        }

        (schema, payload_file, direction)
    } else {
        // Self-describing mode - detect from payload structure
        match detect_direction(&payload_file) {
            Some(DetectedDirection::Response) => {
                // Response: ucp.capabilities, compose and validate full payload
                if verbose {
                    verbose_capabilities(&payload_file, &config);
                    eprintln!("[compose] composing schemas from payload capabilities");
                }
                let direction = determine_direction(request, response, Some(Direction::Response))
                    .unwrap_or(Direction::Response);
                let schema =
                    compose_from_payload(&payload_file, &config).map_err(cli_err(json_output))?;
                (schema, payload_file, direction)
            }
            Some(DetectedDirection::Request) => {
                // JSONRPC request: meta.profile, extract nested payload
                let direction = determine_direction(request, response, Some(Direction::Request))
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

                if verbose {
                    eprintln!("[detect] JSONRPC request: fetching profile {}", profile);
                }

                let capabilities = extract_capabilities_from_profile(profile, &config)
                    .map_err(cli_err(json_output))?;

                // Extract actual payload from envelope (e.g., "checkout" key)
                let (nested_payload, _key) = extract_jsonrpc_payload(&payload_file, &capabilities)
                    .map_err(cli_err(json_output))?;

                if verbose {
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

    let options = ResolveOptions::new(direction, op)
        .strict(strict)
        .def_name(def);
    if verbose {
        eprintln!(
            "[resolve] resolving for {}/{}",
            direction
                .annotation_key()
                .strip_prefix("ucp_")
                .unwrap_or(direction.annotation_key()),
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
        Err(ValidateError::Resolve(e)) => {
            report_error(json_output, &e.to_string());
            Err(e.exit_code() as u8)
        }
        // ValidateError is non_exhaustive: a variant added later must not stop
        // this binary compiling. Report it and exit 2, matching the schema-error
        // class the other arms use.
        Err(e) => {
            report_error(json_output, &e.to_string());
            Err(2)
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

struct GenerateTypesArgs {
    profile: Option<String>,
    capabilities: Vec<String>,
    extensions: Vec<String>,
    schema_dir: Option<PathBuf>,
    vertical: Option<String>,
    schema_local_base: Option<PathBuf>,
    schema_remote_base: Option<String>,
    prune_ambient: bool,
    layered: bool,
    out_dir: Option<PathBuf>,
    self_contained_extensions: bool,
    output: Option<PathBuf>,
    pretty: bool,
}

fn run_generate_types(args: GenerateTypesArgs) -> Result<(), u8> {
    if let (Some(dir), Some(out)) = (&args.schema_dir, &args.output) {
        validate_output_outside_schema_dir(dir, out, OutputDirPolicy::Types)?;
    }
    if let (Some(dir), Some(out_dir)) = (&args.schema_dir, &args.out_dir) {
        // Also check the layered output files and subdirectories so passing an ancestor
        // of `--schema-dir` or a symlinked file target cannot write inside `--schema-dir`.
        for target in [
            out_dir.clone(),
            out_dir.join("manifest.json"),
            out_dir.join("schemas/base"),
            out_dir.join("schemas/base/types.json"),
            out_dir.join("schemas/extensions"),
        ] {
            validate_output_outside_schema_dir(dir, &target, OutputDirPolicy::DisallowInside)?;
        }
    }
    let mut options = GenerateTypesOptions::new()
        .capabilities(args.capabilities)
        .extensions(args.extensions)
        .prune_ambient(args.prune_ambient)
        .self_contained_extensions(args.self_contained_extensions);
    options.profile = args.profile;
    options.schema_dir = args.schema_dir;
    options.vertical = args.vertical;
    options.schema_local_base = args.schema_local_base;
    options.schema_remote_base = args.schema_remote_base;
    if args.layered {
        let out_dir = args.out_dir.ok_or_else(|| {
            report_error(false, "--out-dir is required when --layered is set");
            2u8
        })?;
        let bundle = generate_layered_types(&options).map_err(cli_err(false))?;
        write_layered_bundle(&bundle, &out_dir, args.pretty).map_err(cli_err(false))?;
        return Ok(());
    }
    let bundle = generate_types(&options).map_err(cli_err(false))?;
    write_json_output(&bundle, args.output, args.pretty)
}

#[derive(Clone, Copy)]
enum OutputDirPolicy {
    Types,
    OpenApi,
    DisallowInside,
}

fn validate_output_outside_schema_dir(
    schema_dir: &Path,
    output: &Path,
    policy: OutputDirPolicy,
) -> Result<(), u8> {
    let resolved_dir = resolve_path_for_prefix_check(schema_dir)?;
    let resolved_out = resolve_path_for_prefix_check(output)?;
    let allowed = |n: &str| match policy {
        OutputDirPolicy::OpenApi => n == "openapi.json" || n.ends_with(".openapi.json"),
        OutputDirPolicy::Types => n.ends_with(".types.json"),
        OutputDirPolicy::DisallowInside => false,
    };
    let name_allowed = output
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(allowed)
        && resolved_out
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(allowed);
    if name_allowed {
        return Ok(());
    }
    if resolved_out.starts_with(&resolved_dir) {
        match policy {
            OutputDirPolicy::OpenApi => eprintln!(
                "Error: output file inside --schema-dir must end with '.openapi.json' so subsequent directory scans ignore it: {}",
                output.display()
            ),
            OutputDirPolicy::Types => eprintln!(
                "Error: output file inside --schema-dir must end with '.types.json' so subsequent directory scans ignore it: {}",
                output.display()
            ),
            OutputDirPolicy::DisallowInside => eprintln!(
                "Error: output path cannot be inside --schema-dir because subsequent directory scans would read generated files as source schemas: {}",
                output.display()
            ),
        }
        return Err(2);
    }
    Ok(())
}

fn resolve_path_for_prefix_check(p: &Path) -> Result<PathBuf, u8> {
    resolve_path_with_symlink_depth(p, 0)
}

fn resolve_path_with_symlink_depth(p: &Path, depth: u8) -> Result<PathBuf, u8> {
    if depth > 16 {
        eprintln!(
            "Error: symlink traversal limit exceeded while checking output path: {}",
            p.display()
        );
        return Err(2);
    }
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(|_| p.to_path_buf(), |cwd| cwd.join(p))
    };
    // Walk component-by-component, canonicalizing existing prefixes AND following dangling
    // symlinks via `read_link` (failing closed if symlink depth exceeds 16) so symlinked
    // nonexistent paths pointing into `--schema-dir` are resolved accurately.
    let mut resolved = PathBuf::new();
    for comp in abs.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if let Ok(canon) = resolved.canonicalize() {
                    resolved = canon;
                }
                resolved.pop();
            }
            c => {
                resolved.push(c.as_os_str());
                if let Ok(canon) = resolved.canonicalize() {
                    resolved = canon;
                } else if std::fs::symlink_metadata(&resolved)
                    .is_ok_and(|m| m.file_type().is_symlink())
                {
                    let target = std::fs::read_link(&resolved).map_err(|_| {
                        eprintln!(
                            "Error: cannot read symlink while checking output path: {}",
                            resolved.display()
                        );
                        2u8
                    })?;
                    let next = if target.is_absolute() {
                        target
                    } else {
                        resolved
                            .parent()
                            .map_or_else(|| target.clone(), |parent| parent.join(&target))
                    };
                    resolved = resolve_path_with_symlink_depth(&next, depth + 1)?;
                }
            }
        }
    }
    Ok(resolved)
}

struct GenerateOpenapiArgs {
    profile: Option<String>,
    schema_dir: Option<PathBuf>,
    vertical: Option<String>,
    schema_local_base: Option<PathBuf>,
    schema_remote_base: Option<String>,
    service: Option<String>,
    server_url: Option<String>,
    output: Option<PathBuf>,
    pretty: bool,
}

fn run_generate_openapi(args: GenerateOpenapiArgs) -> Result<(), u8> {
    if let (Some(dir), Some(out)) = (&args.schema_dir, &args.output) {
        validate_output_outside_schema_dir(dir, out, OutputDirPolicy::OpenApi)?;
    }
    let mut options = GenerateOpenApiOptions::default();
    options.profile = args.profile;
    options.schema_dir = args.schema_dir;
    options.vertical = args.vertical;
    options.schema_local_base = args.schema_local_base;
    options.schema_remote_base = args.schema_remote_base;
    if let Some(svc) = args.service {
        options = options.service(svc);
    }
    if let Some(url) = args.server_url {
        options = options.server_url(url);
    }
    let spec = generate_openapi(&options).map_err(cli_err(false))?;
    write_json_output(&spec, args.output, args.pretty)
}

struct GenerateMcpArgs {
    profile: Option<String>,
    schema_dir: Option<PathBuf>,
    vertical: Option<String>,
    capabilities: Vec<String>,
    extensions: Vec<String>,
    schema_local_base: Option<PathBuf>,
    schema_remote_base: Option<String>,
    service: Option<String>,
    include_output_schemas: bool,
    no_compact: bool,
    omit_meta: bool,
    output: Option<PathBuf>,
    pretty: bool,
}

fn run_generate_mcp(args: GenerateMcpArgs) -> Result<(), u8> {
    if let (Some(dir), Some(out)) = (&args.schema_dir, &args.output) {
        validate_output_outside_schema_dir(dir, out, OutputDirPolicy::DisallowInside)?;
    }
    let mut options = GenerateMcpOptions::default()
        .capabilities(args.capabilities)
        .extensions(args.extensions)
        .include_output_schemas(args.include_output_schemas)
        .compact(!args.no_compact)
        .omit_meta(args.omit_meta);
    options.profile = args.profile;
    options.schema_dir = args.schema_dir;
    options.vertical = args.vertical;
    options.schema_local_base = args.schema_local_base;
    options.schema_remote_base = args.schema_remote_base;
    if let Some(svc) = args.service {
        options = options.service(svc);
    }
    let doc = generate_mcp(&options).map_err(cli_err(false))?;
    write_json_output(&doc, args.output, args.pretty)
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
        let roots: Vec<_> = caps.iter().filter(|c| c.extends.is_none()).collect();
        let exts: Vec<_> = caps.iter().filter(|c| c.extends.is_some()).collect();
        eprintln!(
            "[detect] payload with {} capabilities ({} root, {} extensions)",
            caps.len(),
            roots.len(),
            exts.len()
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
    schema_local_base: &Option<PathBuf>,
    schema_remote_base: &Option<String>,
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

fn run_lint(path: &Path, format: &str, strict: bool, quiet: bool) -> Result<(), u8> {
    use ucp_schema::Severity;

    if !matches!(format, "text" | "json") {
        eprintln!("Error: unsupported lint output format: {format}. Use 'text' or 'json'.");
        return Err(2);
    }

    if !path.exists() {
        eprintln!("Error: path not found: {}", path.display());
        return Err(2);
    }

    let result = lint(path, strict);

    if format == "json" {
        println!("{}", serde_json::to_string_pretty(&result).unwrap());
    } else {
        // Text output
        if !quiet {
            println!("Linting {} ...\n", path.display());
        }

        for file_result in &result.results {
            let status_icon = match file_result.status {
                FileStatus::Ok => "\x1b[32m✓\x1b[0m",
                FileStatus::Warning => "\x1b[33m⚠\x1b[0m",
                FileStatus::Error => "\x1b[31m✗\x1b[0m",
            };

            if !quiet || file_result.status != FileStatus::Ok {
                println!("  {} {}", status_icon, file_result.file.display());
            }

            for diag in &file_result.diagnostics {
                let color = match diag.severity {
                    Severity::Error => "\x1b[31m",
                    Severity::Warning => "\x1b[33m",
                };
                if !quiet || diag.severity == Severity::Error {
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
        if result.is_ok() && (!strict || result.warnings == 0) {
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

    if result.is_ok() && (!strict || result.warnings == 0) {
        Ok(())
    } else {
        Err(1)
    }
}
