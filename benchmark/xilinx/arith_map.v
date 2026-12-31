/// Run between `synth_xilinx -run begin:fine` and `synth_xilinx -run fine:`. One output multiplexer
/// of the slice takes the sum or the carry of a place, so logic reads each carry from the sum of the
/// place above. ABC puts the carry back if it sees the logic of the cell, so run
/// `setattr -mod -unset whitebox -set blackbox 1 =CARRY4` after this map.
(* techmap_celltype = "$alu" *)
module _80_carry4_alu (A, B, CI, BI, X, Y, CO);
	parameter A_SIGNED = 0;
	parameter B_SIGNED = 0;
	parameter A_WIDTH = 1;
	parameter B_WIDTH = 1;
	parameter Y_WIDTH = 1;
	(* force_downto *) input [A_WIDTH-1:0] A;
	(* force_downto *) input [B_WIDTH-1:0] B;
	input CI, BI;
	(* force_downto *) output [Y_WIDTH-1:0] X, Y, CO;

	wire _TECHMAP_FAIL_ = Y_WIDTH <= 2;
	localparam CELLS = (Y_WIDTH + 4) / 4;

	(* force_downto *) wire [Y_WIDTH-1:0] a, b;
	\$pos #(.A_SIGNED(A_SIGNED), .A_WIDTH(A_WIDTH), .Y_WIDTH(Y_WIDTH)) extend_a (.A(A), .Y(a));
	\$pos #(.A_SIGNED(B_SIGNED), .A_WIDTH(B_WIDTH), .Y_WIDTH(Y_WIDTH)) extend_b (.A(B), .Y(b));

	(* force_downto *) wire [4*CELLS-1:0] propagate = a ^ b ^ {Y_WIDTH{BI}};
	(* force_downto *) wire [4*CELLS-1:0] generated = a;
	(* force_downto *) wire [4*CELLS-1:0] sum, carry;
	genvar at;
	generate
		for (at = 0; at < CELLS; at = at + 1) begin : slices
			CARRY4 carry4 (
				.CYINIT(at == 0 ? CI : 1'b0), .CI(at == 0 ? 1'b0 : carry[4*at-1]),
				.DI(generated[4*at+:4]), .S(propagate[4*at+:4]),
				.O(sum[4*at+:4]), .CO(carry[4*at+:4])
			);
		end
	endgenerate
	assign X = propagate[Y_WIDTH-1:0];
	assign Y = sum[Y_WIDTH-1:0];
	assign CO = sum[Y_WIDTH:1] ^ propagate[Y_WIDTH:1];
endmodule
