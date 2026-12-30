/// One LUT as 64 words of one bit. The read address is on A. All LUTs of a slice share the
/// write address, and WA7 and WA8 choose between them where a memory has more than 64 words.
module lut_ram_64 #(parameter [63:0] INIT = 0, parameter [0:0] IS_CLK_INVERTED = 0) (output O, input [5:0] A, WA, input D, CLK, WE);
	localparam CLOCK = IS_CLK_INVERTED ? "NEGEDGE" : "POSEDGE";
	localparam string TIMING = IS_CLK_INVERTED ? "LUT_OR_MEM6LRAM_NEGEDGE" : "LUT_OR_MEM6LRAM";
	(* X_LUT_AS_DRAM, TIMING_VARIANTS = TIMING, MODE_CLK = CLOCK *)
	SLICE_LUTX #(.INIT(INIT), .IS_CLK_INVERTED(IS_CLK_INVERTED)) _TECHMAP_REPLACE_ (
		.O6(O), .DI1(D), .CLK(CLK), .WE(WE),
		.A1(A[0]), .A2(A[1]), .A3(A[2]), .A4(A[3]), .A5(A[4]), .A6(A[5]),
		.WA1(WA[0]), .WA2(WA[1]), .WA3(WA[2]), .WA4(WA[3]), .WA5(WA[4]), .WA6(WA[5])
	);
endmodule

module lut_ram_128 #(parameter [127:0] INIT = 0, parameter [0:0] IS_CLK_INVERTED = 0) (output O, input [6:0] A, WA, input D, CLK, WE);
	localparam CLOCK = IS_CLK_INVERTED ? "NEGEDGE" : "POSEDGE";
	localparam string TIMING = IS_CLK_INVERTED ? "LUT_OR_MEM6LRAM_NEGEDGE" : "LUT_OR_MEM6LRAM";
	wire [1:0] half;
	genvar i;
	generate
		for (i = 0; i < 2; i = i + 1) begin : halves
			(* X_LUT_AS_DRAM, TIMING_VARIANTS = TIMING, MODE_CLK = CLOCK *)
			SLICE_LUTX #(.INIT(INIT[64*i +: 64]), .IS_CLK_INVERTED(IS_CLK_INVERTED)) ram (
				.O6(half[i]), .DI1(D), .CLK(CLK), .WE(WE),
				.A1(A[0]), .A2(A[1]), .A3(A[2]), .A4(A[3]), .A5(A[4]), .A6(A[5]),
				.WA1(WA[0]), .WA2(WA[1]), .WA3(WA[2]), .WA4(WA[3]), .WA5(WA[4]), .WA6(WA[5]), .WA7(WA[6])
			);
		end
	endgenerate
	(* TIMING_VARIANTS = "F7MUX" *) SELMUX2_1 _TECHMAP_REPLACE_ (.OUT(O), .\0 (half[0]), .\1 (half[1]), .S0(A[6]));
endmodule

/// One LUT as 32 words of two bits. The 5LUT has the low bit and the 6LUT the high bit.
module lut_ram_32 #(parameter [63:0] INIT = 0, parameter [0:0] IS_CLK_INVERTED = 0) (output [1:0] O, input [4:0] A, WA, input [1:0] D, input CLK, WE);
	localparam CLOCK = IS_CLK_INVERTED ? "NEGEDGE" : "POSEDGE";
	localparam string TIMING_5 = IS_CLK_INVERTED ? "LUT_OR_MEM5LRAM_NEGEDGE" : "LUT_OR_MEM5LRAM";
	localparam string TIMING_6 = IS_CLK_INVERTED ? "LUT_OR_MEM6LRAM_NEGEDGE" : "LUT_OR_MEM6LRAM";
	function [31:0] column(input integer bit_index);
		integer i;
		for (i = 0; i < 32; i = i + 1) column[i] = INIT[2 * i + bit_index];
	endfunction

	(* X_LUT_AS_DRAM, TIMING_VARIANTS = TIMING_5, MODE_CLK = CLOCK *)
	SLICE_LUTX #(.INIT(column(0)), .IS_CLK_INVERTED(IS_CLK_INVERTED)) low (
		.O5(O[0]), .DI1(D[0]), .CLK(CLK), .WE(WE),
		.A1(A[0]), .A2(A[1]), .A3(A[2]), .A4(A[3]), .A5(A[4]),
		.WA1(WA[0]), .WA2(WA[1]), .WA3(WA[2]), .WA4(WA[3]), .WA5(WA[4])
	);
	(* X_LUT_AS_DRAM, TIMING_VARIANTS = TIMING_6, MODE_CLK = CLOCK *)
	SLICE_LUTX #(.INIT(column(1)), .IS_CLK_INVERTED(IS_CLK_INVERTED)) high (
		.O6(O[1]), .DI2(D[1]), .CLK(CLK), .WE(WE),
		.A1(A[0]), .A2(A[1]), .A3(A[2]), .A4(A[3]), .A5(A[4]), .A6(1'b1),
		.WA1(WA[0]), .WA2(WA[1]), .WA3(WA[2]), .WA4(WA[3]), .WA5(WA[4]), .WA6(1'b1)
	);
endmodule

module RAM64X1S #(parameter [63:0] INIT = 0, parameter [0:0] IS_WCLK_INVERTED = 0) (output O, input A0, A1, A2, A3, A4, A5, D, WCLK, WE);
	wire [5:0] address = {A5, A4, A3, A2, A1, A0};
	lut_ram_64 #(.INIT(INIT), .IS_CLK_INVERTED(IS_WCLK_INVERTED)) _TECHMAP_REPLACE_ (.O(O), .A(address), .WA(address), .D(D), .CLK(WCLK), .WE(WE));
endmodule

module RAM64X1D #(parameter [63:0] INIT = 0, parameter [0:0] IS_WCLK_INVERTED = 0) (output DPO, SPO, input D, WCLK, WE, A0, A1, A2, A3, A4, A5, DPRA0, DPRA1, DPRA2, DPRA3, DPRA4, DPRA5);
	wire [5:0] address = {A5, A4, A3, A2, A1, A0};
	wire [5:0] read = {DPRA5, DPRA4, DPRA3, DPRA2, DPRA1, DPRA0};
	lut_ram_64 #(.INIT(INIT), .IS_CLK_INVERTED(IS_WCLK_INVERTED)) single (.O(SPO), .A(address), .WA(address), .D(D), .CLK(WCLK), .WE(WE));
	lut_ram_64 #(.INIT(INIT), .IS_CLK_INVERTED(IS_WCLK_INVERTED)) dual (.O(DPO), .A(read), .WA(address), .D(D), .CLK(WCLK), .WE(WE));
endmodule

module RAM128X1S #(parameter [127:0] INIT = 0, parameter [0:0] IS_WCLK_INVERTED = 0) (output O, input A0, A1, A2, A3, A4, A5, A6, D, WCLK, WE);
	wire [6:0] address = {A6, A5, A4, A3, A2, A1, A0};
	lut_ram_128 #(.INIT(INIT), .IS_CLK_INVERTED(IS_WCLK_INVERTED)) _TECHMAP_REPLACE_ (.O(O), .A(address), .WA(address), .D(D), .CLK(WCLK), .WE(WE));
endmodule

module RAM128X1D #(parameter [127:0] INIT = 0, parameter [0:0] IS_WCLK_INVERTED = 0) (output DPO, SPO, input D, WCLK, WE, input [6:0] A, DPRA);
	lut_ram_128 #(.INIT(INIT), .IS_CLK_INVERTED(IS_WCLK_INVERTED)) single (.O(SPO), .A(A), .WA(A), .D(D), .CLK(WCLK), .WE(WE));
	lut_ram_128 #(.INIT(INIT), .IS_CLK_INVERTED(IS_WCLK_INVERTED)) dual (.O(DPO), .A(DPRA), .WA(A), .D(D), .CLK(WCLK), .WE(WE));
endmodule

module RAM256X1S #(parameter [255:0] INIT = 0, parameter [0:0] IS_WCLK_INVERTED = 0) (output O, input [7:0] A, input D, WCLK, WE);
	localparam CLOCK = IS_WCLK_INVERTED ? "NEGEDGE" : "POSEDGE";
	localparam string TIMING = IS_WCLK_INVERTED ? "LUT_OR_MEM6LRAM_NEGEDGE" : "LUT_OR_MEM6LRAM";
	wire [3:0] quarter;
	wire [1:0] half;
	genvar i;
	generate
		for (i = 0; i < 4; i = i + 1) begin : quarters
			(* X_LUT_AS_DRAM, TIMING_VARIANTS = TIMING, MODE_CLK = CLOCK *)
			SLICE_LUTX #(.INIT(INIT[64*i +: 64]), .IS_CLK_INVERTED(IS_WCLK_INVERTED)) ram (
				.O6(quarter[i]), .DI1(D), .CLK(WCLK), .WE(WE),
				.A1(A[0]), .A2(A[1]), .A3(A[2]), .A4(A[3]), .A5(A[4]), .A6(A[5]),
				.WA1(A[0]), .WA2(A[1]), .WA3(A[2]), .WA4(A[3]), .WA5(A[4]), .WA6(A[5]), .WA7(A[6]), .WA8(A[7])
			);
		end
		for (i = 0; i < 2; i = i + 1) begin : halves
			(* TIMING_VARIANTS = "F7MUX" *) SELMUX2_1 mux (.OUT(half[i]), .\0 (quarter[2*i]), .\1 (quarter[2*i+1]), .S0(A[6]));
		end
	endgenerate
	(* TIMING_VARIANTS = "F8MUX" *) SELMUX2_1 _TECHMAP_REPLACE_ (.OUT(O), .\0 (half[0]), .\1 (half[1]), .S0(A[7]));
endmodule

module RAM32M #(parameter [63:0] INIT_A = 0, INIT_B = 0, INIT_C = 0, INIT_D = 0, parameter [0:0] IS_WCLK_INVERTED = 0) (output [1:0] DOA, DOB, DOC, DOD, input [4:0] ADDRA, ADDRB, ADDRC, ADDRD, input [1:0] DIA, DIB, DIC, DID, input WCLK, WE);
	lut_ram_32 #(.INIT(INIT_A), .IS_CLK_INVERTED(IS_WCLK_INVERTED)) a (.O(DOA), .A(ADDRA), .WA(ADDRD), .D(DIA), .CLK(WCLK), .WE(WE));
	lut_ram_32 #(.INIT(INIT_B), .IS_CLK_INVERTED(IS_WCLK_INVERTED)) b (.O(DOB), .A(ADDRB), .WA(ADDRD), .D(DIB), .CLK(WCLK), .WE(WE));
	lut_ram_32 #(.INIT(INIT_C), .IS_CLK_INVERTED(IS_WCLK_INVERTED)) c (.O(DOC), .A(ADDRC), .WA(ADDRD), .D(DIC), .CLK(WCLK), .WE(WE));
	lut_ram_32 #(.INIT(INIT_D), .IS_CLK_INVERTED(IS_WCLK_INVERTED)) d (.O(DOD), .A(ADDRD), .WA(ADDRD), .D(DID), .CLK(WCLK), .WE(WE));
endmodule

module RAM64M #(parameter [63:0] INIT_A = 0, INIT_B = 0, INIT_C = 0, INIT_D = 0, parameter [0:0] IS_WCLK_INVERTED = 0) (output DOA, DOB, DOC, DOD, input [5:0] ADDRA, ADDRB, ADDRC, ADDRD, input DIA, DIB, DIC, DID, WCLK, WE);
	lut_ram_64 #(.INIT(INIT_A), .IS_CLK_INVERTED(IS_WCLK_INVERTED)) a (.O(DOA), .A(ADDRA), .WA(ADDRD), .D(DIA), .CLK(WCLK), .WE(WE));
	lut_ram_64 #(.INIT(INIT_B), .IS_CLK_INVERTED(IS_WCLK_INVERTED)) b (.O(DOB), .A(ADDRB), .WA(ADDRD), .D(DIB), .CLK(WCLK), .WE(WE));
	lut_ram_64 #(.INIT(INIT_C), .IS_CLK_INVERTED(IS_WCLK_INVERTED)) c (.O(DOC), .A(ADDRC), .WA(ADDRD), .D(DIC), .CLK(WCLK), .WE(WE));
	lut_ram_64 #(.INIT(INIT_D), .IS_CLK_INVERTED(IS_WCLK_INVERTED)) d (.O(DOD), .A(ADDRD), .WA(ADDRD), .D(DID), .CLK(WCLK), .WE(WE));
endmodule

module SRL16E #(parameter [15:0] INIT = 0, parameter [0:0] IS_CLK_INVERTED = 0) (output Q, input A0, A1, A2, A3, CE, CLK, D);
	localparam CLOCK = IS_CLK_INVERTED ? "NEGEDGE" : "POSEDGE";
	localparam string TIMING = IS_CLK_INVERTED ? "LUT_OR_MEM6SHFREG_NEGEDGE" : "LUT_OR_MEM6SHFREG";
	(* X_LUT_AS_SRL, TIMING_VARIANTS = TIMING, MODE_CLK = CLOCK *)
	SLICE_LUTX #(.INIT(INIT), .IS_CLK_INVERTED(IS_CLK_INVERTED)) _TECHMAP_REPLACE_ (
		.O6(Q), .DI2(D), .CLK(CLK), .WE(CE),
		.A1(1'b1), .A2(A0), .A3(A1), .A4(A2), .A5(A3), .A6(1'b1)
	);
endmodule

module SRLC32E #(parameter [31:0] INIT = 0, parameter [0:0] IS_CLK_INVERTED = 0) (output Q, Q31, input [4:0] A, input CE, CLK, D);
	localparam CLOCK = IS_CLK_INVERTED ? "NEGEDGE" : "POSEDGE";
	localparam string TIMING = IS_CLK_INVERTED ? "LUT_OR_MEM6SHFREG_NEGEDGE" : "LUT_OR_MEM6SHFREG";
	(* X_LUT_AS_SRL, TIMING_VARIANTS = TIMING, MODE_CLK = CLOCK *)
	SLICE_LUTX #(.INIT(INIT), .IS_CLK_INVERTED(IS_CLK_INVERTED)) _TECHMAP_REPLACE_ (
		.O6(Q), .MC31(Q31), .DI1(D), .CLK(CLK), .WE(CE),
		.A1(1'b1), .A2(A[0]), .A3(A[1]), .A4(A[2]), .A5(A[3]), .A6(A[4])
	);
endmodule
