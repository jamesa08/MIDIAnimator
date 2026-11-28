// @ts-nocheck
import React, { ReactNode, useCallback, useState, useEffect, useRef } from "react";
import { NodeResizeControl, Position, useNodeId, useStore, useUpdateNodeInternals } from "@xyflow/react";
import "@xyflow/react/dist/base.css";
import NodeHeader from "./NodeHeader";
import { multiSocketStyle, socketStyle } from "../utils/sockets";
import { nodeColors } from "../styles";
import { memo } from "react";
import ErrorBadge, { SuccessBadge, useNodeError, useStale, useWriteStatus } from "../components/nodegraph/ErrorBadge";
import SocketTag from "../components/nodegraph/SocketTag";
import SocketHandle from "../components/nodegraph/SocketHandle";
import CollapsedSockets, { collapsedHeight } from "../components/nodegraph/CollapsedSockets";
import { useCollapse, useSetInputs } from "../utils/graphOps";
import { NumberBox } from "../components/NumberBox";
import { useGroupContext } from "../contexts/GroupContext";
import { TILE_HEADER, tileTitle, useSimplified } from "../components/nodegraph/simplified";

const handleStyle = {
    width: "14px",
    height: "14px",
    display: "flex",
    justifyContent: "center",
    alignItems: "center",
    position: "absolute",
};

/// base node for creating nodes
/// @param nodeData: the data for the node (NOT reactflow data)
/// @param inject: map of handles with ui elements to inject into the handle
/// @param hidden: map of handles to hide, good for when you want to hide a handle but want to write data to it (ui element)
/// @param executor: function to execute when the node is executed. only should be used for nodes that use JS execution
/// @param dynamicHandles: map of handles to add to the node. looks exactly like handles found in `default_nodes.json`. good for when you want to add handles to a node that are not in the node data, dynamically as a UI feature
/// @param labels: map of handles to ui elements shown in place of their name, next to the socket
/// @param data: reactflow data
/// @param headerExtra: shown at the right end of the header, e.g. the open button on group nodes
/// @param hideValues: map of inputs whose typed in value isn't shown under them, e.g. scene writer's keyframes
/// @param children: shown under the handles, e.g. the curve preview on Animation Generator
/// @param minHeight: the node's height can be dragged from its bottom edge and corner too, down to this, e.g. the viewer
/// @param fill: the node has a height of its own, its inside takes what's left of it
/// @param bare: no header, one row: the first input's socket on the left, the first output's on the right and the
/// input's `labels` entry between them, e.g. Combine Animations in the note map. it can't be collapsed or resized
/// @param tile: the picture of its result the node shows in the simplified view, e.g. its curve preview. without one
/// it's its name alone there
function BaseNode({ nodeData, inject, hidden, executor, dynamicHandles, labels, data, headerExtra, hideValues, children, minHeight, fill, bare, tile }: { nodeData: any; inject?: any; executor?: any; hidden?: any; dynamicHandles?: any; labels?: any; data: any; headerExtra?: ReactNode; hideValues?: any; children?: ReactNode; minHeight?: number; fill?: boolean; bare?: boolean; tile?: ReactNode }) {
    // iterate over handles
    let handleObjects = [];

    // previews (nodes panel, drag ghost) get "preview", or an object with preview set when they need data (group nodes)
    let preview = data === "preview" || data?.preview === true;
    // a node's own error from the last run, else the error of the last write to Blender it made (or a group inside it made)
    const write = useWriteStatus();
    const error = useNodeError() ?? write.error;
    // Blender doesn't have what it would write now, its title is italic until it writes
    const stale = useStale() && !preview;
    // collapsed to its header (the caret, H), its sockets are drawn down the header's ends
    const collapsed = !preview && !bare && data?.collapsed === true;
    const { editable } = useGroupContext();
    const setCollapsed = useCollapse();
    const setInputs = useSetInputs();

    // the inputs something is connected to, joined so the node only draws again when they change.
    // stored edges are reversed, `source`/`sourceHandle` is the node taking the value and its input
    const nodeId = useNodeId();
    const connectedInputs = useCallback((s) => s.edges.flatMap((e) => (e.source === nodeId ? [e.sourceHandle] : [])).join("\n"), [nodeId]);
    const connected = useStore(connectedInputs).split("\n");
    // and the outputs, which a tile in the simplified view draws alone
    const connectedOutputs = useCallback((s) => s.edges.flatMap((e) => (e.target === nodeId ? [e.targetHandle] : [])).join("\n"), [nodeId]);
    const connectedOut = useStore(connectedOutputs).split("\n");
    const simplified = useSimplified() && !preview && !bare;

    // a multi input's socket grows with its links, react flow has to measure it again to put their ends in place
    const multiInputs = (nodeData?.handles?.inputs ?? [])
        .filter((h) => h.multi)
        .map((h) => `${h.id}:${connected.filter((c) => c === h.id).length}`)
        .join(",");
    const updateNodeInternals = useUpdateNodeInternals();
    // and a socket hidden or shown (a mode taking an output away) is a handle gone or back, measured again too
    const hiddenSockets = Object.keys(hidden ?? {})
        .filter((id) => hidden[id])
        .join(",");
    useEffect(() => {
        if (multiInputs && nodeId && !preview) updateNodeInternals(nodeId);
    }, [multiInputs, nodeId, preview, updateNodeInternals]);
    // react flow measures a new node itself, only a change after that
    const measuredHidden = useRef(hiddenSockets);
    useEffect(() => {
        if (measuredHidden.current === hiddenSockets) return;
        measuredHidden.current = hiddenSockets;
        if (nodeId && !preview) updateNodeInternals(nodeId);
    }, [hiddenSockets, nodeId, preview, updateNodeInternals]);

    // the sockets drawn on the expanded node, a collapsed one draws them on its ends
    const visibleHandles = (side: string) => (nodeData == null ? [] : [...nodeData["handles"][side], ...(dynamicHandles?.[side] ?? [])].filter((handle) => !hidden?.[handle["id"]]));

    // a socket on its row's left (input) or right (output) end, with its signal tag
    const drawSocket = (handle: any, input: boolean, multi: any) => {
        const side = input ? "inputs" : "outputs";
        const tag = preview ? undefined : data?.[input ? "input_tags" : "output_tags"]?.[handle["id"]];
        const style = { ...(input ? { ...handleStyle, left: "-13px" } : { ...handleStyle, right: "-13px" }), ...socketStyle(handle["data_type"]), ...multi };
        return (
            <>
                {/* previews live outside a flow, Handle needs its store so draw a look alike with the same classes */}
                {preview ? <div className={`react-flow__handle react-flow__handle-${input ? "left" : "right"}`} style={style}></div> : <SocketHandle id={handle["id"]} side={side} multi={!!multi} type={input ? "source" : "target"} position={input ? Position.Left : Position.Right} style={style} />}
                {tag && <SocketTag side={side} socket={handle["id"]} name={tag} dataType={handle["data_type"]} />}
            </>
        );
    };
    // a bare node's output shares its first input's row
    const bareInput = bare ? visibleHandles("inputs")[0] : undefined;
    const bareOutput = bare ? visibleHandles("outputs")[0] : undefined;

    // the simplified view's tile: the node's own name (its label, else what it holds, else its type) over its picture,
    // only its connected sockets down its ends. tiles are all one size (simplified.ts), the ones with no picture are
    // their name alone
    if (simplified) {
        const ins = visibleHandles("inputs").filter((h) => connected.includes(h.id));
        const outs = visibleHandles("outputs").filter((h) => connectedOut.includes(h.id));
        const title = data?.label || tileTitle(nodeData?.id, data?.inputs, connected) || nodeData?.name || "";
        return (
            <div className={`node node-tile${tile ? "" : " node-tile-name"}${error ? " node-error" : ""}`} style={{ ...nodeColors(nodeData?.category), ...(tile ? {} : { height: Math.max(TILE_HEADER, collapsedHeight(ins, outs)) }) }}>
                <NodeHeader label={title} italic={stale}>
                    {error && <ErrorBadge message={error} size={16} />}
                </NodeHeader>
                {tile && <div className="node-tile-picture">{tile}</div>}
                <CollapsedSockets inputs={ins} outputs={outs} />
            </div>
        );
    }

    if (nodeData != null && !collapsed) {
        const handleTypes = ["outputs", "inputs"];
        for (let handleType of handleTypes) {
            let rfHandleType: boolean = false;
            if (handleType == "inputs") {
                rfHandleType = true;
            }

            let dynHandleArray = dynamicHandles == null || dynamicHandles[handleType] == undefined ? [] : dynamicHandles[handleType];

            for (let handle of [...nodeData["handles"][handleType], ...dynHandleArray]) {
                if (bare && !rfHandleType) continue;
                let uiInject = <></>;
                let uiHidden = false;

                if (inject != null && inject[handle["id"]] != null) {
                    uiInject = inject[handle["id"]];
                }

                if (hidden != null && hidden[handle["id"]] != null) {
                    uiHidden = hidden[handle["id"]];
                }

                // a number input with a default is typed in beside its socket, like Blender's, unless something is
                // connected to it or the node draws its own. emptied, it's back to the default
                const numberBox =
                    rfHandleType && !uiHidden && handle["data_type"] === "f64" && handle["default"] !== undefined && labels?.[handle["id"]] === undefined && inject?.[handle["id"]] == null && !connected.includes(handle["id"]) ? (
                        <NumberBox label={handle["name"]} value={preview ? handle["default"] : (data?.inputs?.[handle["id"]] ?? handle["default"])} readOnly={preview || !editable} onChange={(v) => setInputs(nodeId, { [handle["id"]]: v })} onClear={() => setInputs(nodeId, { [handle["id"]]: null })} className="border border-gray-400 rounded" />
                    ) : undefined;
                // a value typed in for an input without a widget (properties panel, MCP) shows under it, unless a
                // connection's value is used instead or it's the input's default. a label of the node's own is its widget
                let value = rfHandleType && !preview && !uiHidden && !numberBox && labels?.[handle["id"]] === undefined && !hideValues?.[handle["id"]] && inject?.[handle["id"]] == null && !connected.includes(handle["id"]) ? data?.inputs?.[handle["id"]] : undefined;
                if (value === handle["default"]) value = undefined;
                // a multi input's socket is a pill as tall as its links need, its row makes room for it
                const multi = rfHandleType && handle["multi"] ? multiSocketStyle(preview ? 0 : connected.filter((c) => c === handle["id"]).length) : null;
                const rowStyle = multi ? { minHeight: multi.height, alignItems: "center" } : {};
                // a bare node's row holds its output too, and its error badge since it has no header
                const bareRow = handle === bareInput;

                const buildHandle = (
                    <>
                        <div className={`node-field field-${handleType}`} style={{ position: "relative", display: uiHidden ? "none" : bareRow ? "flex" : "inherit", ...(bareRow ? { alignItems: "center", gap: "4px" } : {}), ...rowStyle }}>
                            {labels?.[handle["id"]] ?? numberBox ?? <span style={{ float: rfHandleType ? "left" : "right", marginLeft: rfHandleType ? "" : "auto" }}>{handle["name"]}</span>}
                            {/* a hidden socket has no handle, a link still on it (an output a mode took away) isn't drawn */}
                            {!uiHidden && drawSocket(handle, rfHandleType, multi)}
                            {bareRow && error && !preview && <ErrorBadge message={error} size={16} />}
                            {bareRow && bareOutput && drawSocket(bareOutput, false, null)}
                        </div>
                        {value != null && (typeof value === "object" ? <div className="node-field node-value node-value-json">{JSON.stringify(value)}</div> : <div className="node-field node-value">{String(value)}</div>)}
                        {uiInject}
                    </>
                );
                handleObjects.push(buildHandle);
            }
        }
    }

    return (
        <div className={`node${preview ? " preview" : ""}${error && !preview ? " node-error" : ""}${fill && !collapsed ? " node-fill" : ""}${collapsed ? " node-collapsed" : ""}`} style={{ ...nodeColors(nodeData?.category), ...(collapsed ? { minHeight: collapsedHeight(visibleHandles("inputs"), visibleHandles("outputs")) } : {}) }}>
            {!bare && (
                <NodeHeader label={nodeData == null ? "" : (!preview && data?.label) || nodeData["name"]} italic={stale} collapsed={collapsed} onToggle={!preview && editable && nodeId ? () => setCollapsed(nodeId, !collapsed) : undefined}>
                    {error && !preview && <ErrorBadge message={error} size={16} />}
                    {!error && write.written && !stale && !preview && <SuccessBadge size={16} />}
                    {headerExtra}
                </NodeHeader>
            )}
            {!bare && <NodeResizeControl minWidth={200} maxWidth={1000} variant="line" />}
            {minHeight !== undefined && !collapsed && (
                <>
                    <NodeResizeControl minWidth={200} maxWidth={1000} minHeight={minHeight} position="bottom" variant="line" />
                    <NodeResizeControl minWidth={200} maxWidth={1000} minHeight={minHeight} position="bottom-right" />
                </>
            )}
            {collapsed ? (
                <CollapsedSockets inputs={visibleHandles("inputs")} outputs={visibleHandles("outputs")} />
            ) : (
                <div className="node-inner flex flex-col">
                    {handleObjects.map((handle, index) => (
                        <React.Fragment key={index}>{handle}</React.Fragment>
                    ))}
                    {children}
                </div>
            )}
        </div>
    );
}

export default memo(BaseNode);
