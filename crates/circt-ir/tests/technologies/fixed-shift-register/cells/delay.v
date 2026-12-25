module \$delay #(parameter DEPTH = 4) (input CLK, D, output Q);
	reg [DEPTH-1:0] stages = 0;
	always @(posedge CLK) stages <= {stages[DEPTH-2:0], D};
	assign Q = stages[DEPTH-1];
endmodule
