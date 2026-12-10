import * as cp from "child_process";
import * as vscode from "vscode";
import {
    LanguageClient,
    LanguageClientOptions,
    ServerOptions,
    TransportKind,
} from "vscode-languageclient/node";
import { Trace } from "vscode-languageserver-protocol";

let client: LanguageClient | undefined;

function getFerraPath(): string {
    const config = vscode.workspace.getConfiguration("ferra");
    const serverPath = config.get<string>("serverPath", "ferra");
    return serverPath && serverPath.trim().length > 0 ? serverPath.trim() : "ferra";
}

function getTrace(): Trace {
    const config = vscode.workspace.getConfiguration("ferra");
    switch (config.get<string>("trace", "off")) {
        case "messages":
            return Trace.Messages;
        case "verbose":
            return Trace.Verbose;
        default:
            return Trace.Off;
    }
}

function getActiveFerraDocument(): vscode.TextDocument | undefined {
    const editor = vscode.window.activeTextEditor;
    if (!editor) {
        void vscode.window.showWarningMessage("Ferra: no active editor.");
        return undefined;
    }
    if (editor.document.languageId !== "ferra") {
        void vscode.window.showWarningMessage("Ferra: the active file is not a Ferra (.fer) file.");
        return undefined;
    }
    return editor.document;
}

async function checkFerraBinary(ferraPath: string): Promise<void> {
    await new Promise<void>((resolve) => {
        cp.execFile(ferraPath, ["--version"], (error) => {
            if (error) {
                void vscode.window
                    .showWarningMessage(
                        `Ferra: could not run "${ferraPath}". Install the Ferra compiler and make sure it is on your PATH, or set the "ferra.serverPath" setting to its location.`,
                        "Open Settings",
                    )
                    .then((choice) => {
                        if (choice === "Open Settings") {
                            void vscode.commands.executeCommand(
                                "workbench.action.openSettings",
                                "ferra.serverPath",
                            );
                        }
                    });
            }
            resolve();
        });
    });
}

function startLanguageClient(context: vscode.ExtensionContext): void {
    const ferraPath = getFerraPath();

    const serverOptions: ServerOptions = {
        args: ["lsp"],
        command: ferraPath,
        transport: TransportKind.stdio,
    };

    const clientOptions: LanguageClientOptions = {
        documentSelector: [{ language: "ferra", scheme: "file" }],
        outputChannel: vscode.window.createOutputChannel("Ferra"),
    };

    client = new LanguageClient("ferra", "Ferra Language Server", serverOptions, clientOptions);
    context.subscriptions.push(client);
    void client.start();
    // vscode-languageclient v9 has no `trace` client option; tracing is
    // applied after start via setTrace().
    void client.setTrace(getTrace());
}

function registerCommands(context: vscode.ExtensionContext): void {
    // Format: save the document, run `ferra fmt <file>` (which formats the
    // file in place), then revert the editor buffer so it reloads the
    // formatted content from disk. Formatting is NOT provided via LSP.
    context.subscriptions.push(
        vscode.commands.registerCommand("ferra.formatFile", async () => {
            const document = getActiveFerraDocument();
            if (!document) {
                return;
            }
            const ferraPath = getFerraPath();
            const filePath = document.uri.fsPath;
            try {
                await document.save();
            } catch (error) {
                void vscode.window.showErrorMessage(
                    `Ferra: could not save ${filePath}: ${error instanceof Error ? error.message : String(error)}`,
                );
                return;
            }
            cp.execFile(ferraPath, ["fmt", filePath], (error, stdout, stderr) => {
                if (error) {
                    const detail = (stderr || stdout || error.message).trim();
                    void vscode.window.showErrorMessage(`Ferra: \`ferra fmt\` failed: ${detail}`);
                    return;
                }
                // Reload the buffer from disk; the file on disk now holds the
                // formatted content. The document is saved, so revert is safe.
                void vscode.commands.executeCommand("workbench.action.files.revert");
            });
        }),
    );

    const runInTerminal = (subcommand: "run" | "check") => {
        const document = getActiveFerraDocument();
        if (!document) {
            return;
        }
        const ferraPath = getFerraPath();
        const filePath = document.uri.fsPath;
        const terminal = vscode.window.createTerminal("Ferra");
        terminal.show();
        terminal.sendText(`${ferraPath} ${subcommand} "${filePath}"`);
    };

    context.subscriptions.push(
        vscode.commands.registerCommand("ferra.runFile", () => runInTerminal("run")),
    );
    context.subscriptions.push(
        vscode.commands.registerCommand("ferra.checkFile", () => runInTerminal("check")),
    );
}

export function activate(context: vscode.ExtensionContext): void {
    registerCommands(context);
    void checkFerraBinary(getFerraPath());
    startLanguageClient(context);
}

export function deactivate(): Thenable<void> | undefined {
    if (!client) {
        return undefined;
    }
    return client.stop();
}
