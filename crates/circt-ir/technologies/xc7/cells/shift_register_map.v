module \$shift_register #(
	parameter DEPTH = 32, FALLING = 0,
	parameter [DEPTH-1:0] START = 0
) (
	input CLK, EN, D,
	input [$clog2(DEPTH)-1:0] TAP,
	output Q, LAST
);
	localparam CELLS = DEPTH / 32;
	wire [CELLS:0] chain;
	wire [CELLS-1:0] taps;
	assign chain[0] = D;
	assign LAST = chain[CELLS];

	genvar i;
	generate
		for (i = 0; i < CELLS; i = i + 1) begin : cells
			SRLC32E #(.INIT(START[32*i +: 32]), .IS_CLK_INVERTED(FALLING != 0)) srl (
				.A(TAP[4:0]), .CE(EN), .CLK(CLK), .D(chain[i]), .Q(taps[i]), .Q31(chain[i+1])
			);
		end
		if (CELLS == 1)
			assign Q = taps[0];
		else
			MUXF7 mux (.I0(taps[0]), .I1(taps[1]), .S(TAP[5]), .O(Q));
	endgenerate
endmodule
