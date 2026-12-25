/*
 *  yosys -- Yosys Open SYnthesis Suite
 *
 *  Copyright (C) 2012  Claire Xenia Wolf <claire@yosyshq.com>
 *                2019  Eddie Hung    <eddie@fpgeh.com>
 *
 *  Permission to use, copy, modify, and/or distribute this software for any
 *  purpose with or without fee is hereby granted, provided that the above
 *  copyright notice and this permission notice appear in all copies.
 *
 *  THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
 *  WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
 *  MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
 *  ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
 *  WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
 *  ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
 *  OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
 *
 */

// The shift registers of 7 series, from the definition of `$__XILINX_SHREG_` in Yosys. The loops, the mux of a tap above 128 stages and the order of INIT are new: bit 0 belongs to the stage behind D.

module \$__SHIFT_REGISTER #(
	parameter DEPTH = 2,
	parameter [DEPTH-1:0] INIT = 0,
	parameter CLKPOL = 1,
	parameter _TECHMAP_CONSTMSK_L_ = 0
) (
	input C,
	input D,
	input E,
	input [31:0] L,
	output Q
);
	localparam FIXED = &_TECHMAP_CONSTMSK_L_;
	localparam ENDS_IN_FLIP_FLOP = FIXED && DEPTH % 16 == 1;
	localparam LENGTH = DEPTH - ENDS_IN_FLIP_FLOP;
	localparam CELLS = (LENGTH + 31) / 32;
	localparam GROUPS = (CELLS + 3) / 4;

	wire [CELLS:0] chain;
	wire [CELLS-1:0] taps;
	assign chain[0] = D;

	genvar i;
	generate
		for (i = 0; i < CELLS; i = i + 1) begin : cells
			localparam STAGES = i == CELLS - 1 ? LENGTH - 32 * i : 32;
			localparam LAST = STAGES - 1;
			wire [4:0] address = FIXED ? LAST : L[4:0];
			if (STAGES > 16) begin
				SRLC32E #(
					.INIT(INIT[32*i +: STAGES]),
					.IS_CLK_INVERTED(CLKPOL == 0)
				) srl (.A(address), .CE(E), .CLK(C), .D(chain[i]), .Q(taps[i]), .Q31(chain[i+1]));
			end else begin
				SRL16E #(
					.INIT(INIT[32*i +: STAGES]),
					.IS_CLK_INVERTED(CLKPOL == 0)
				) srl (.A0(address[0]), .A1(address[1]), .A2(address[2]), .A3(address[3]), .CE(E), .CLK(C), .D(chain[i]), .Q(taps[i]));
				assign chain[i+1] = 1'b0;
			end
		end

		if (ENDS_IN_FLIP_FLOP) begin
			if (CLKPOL == 0)
				FDRE_1 #(.INIT(INIT[DEPTH-1])) _TECHMAP_REPLACE_ (.D(taps[CELLS-1]), .Q(Q), .C(C), .CE(E), .R(1'b0));
			else
				FDRE #(.INIT(INIT[DEPTH-1])) _TECHMAP_REPLACE_ (.D(taps[CELLS-1]), .Q(Q), .C(C), .CE(E), .R(1'b0));
		end else if (FIXED) begin
			assign Q = taps[CELLS-1];
		end else begin
			wire [GROUPS-1:0] groups;
			for (i = 0; i < GROUPS; i = i + 1) begin : muxes
				localparam MEMBERS = i == GROUPS - 1 ? CELLS - 4 * i : 4;
				if (MEMBERS == 1) begin
					assign groups[i] = taps[4*i];
				end else if (MEMBERS == 2) begin
					MUXF7 mux (.I0(taps[4*i]), .I1(taps[4*i+1]), .S(L[5]), .O(groups[i]));
				end else begin
					wire low, high;
					MUXF7 mux_low (.I0(taps[4*i]), .I1(taps[4*i+1]), .S(L[5]), .O(low));
					if (MEMBERS == 4)
						MUXF7 mux_high (.I0(taps[4*i+2]), .I1(taps[4*i+3]), .S(L[5]), .O(high));
					else
						MUXF7 mux_high (.I0(taps[4*i+2]), .I1(1'b0), .S(L[5]), .O(high));
					MUXF8 mux (.I0(low), .I1(high), .S(L[6]), .O(groups[i]));
				end
			end
			if (GROUPS == 1)
				assign Q = groups[0];
			else
				assign Q = groups[L[31:7]];
		end
	endgenerate
endmodule
